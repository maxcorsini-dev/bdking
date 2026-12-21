//! bdking: interfaccia grafica.
//!
//! Flusso: apri una cartella Blu-ray in chiaro, scegli il titolo, bdking misura
//! quanto pesa ogni traccia e mostra con una barra se il risultato entra nel
//! supporto scelto con una copia diretta o se serve ricodificare il video.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod space_bar;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bdr_formats::disc::{Disc, TitleAnalysis};
use bdr_formats::ts::{Progress, ScanMode};
use bdr_formats::Codec;
use bdr_job::runner::{JobState, Outcome};
use bdr_job::{
    AudioCodec, AudioTrack, Encoder, JobSpec, Output, Reencode, SubtitleTrack, VideoCodec,
    VideoTrack,
};
use bdr_plan::fit::{fit, keep_only_languages, FitInput, FitReport, Track, TrackKind, Verdict};
use bdr_plan::Target;
use bdr_tools::{Found, Tool};
use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("bdking")
            .with_inner_size([1100.0, 780.0])
            .with_min_inner_size([800.0, 560.0]),
        ..Default::default()
    };
    // `bdking <cartella>` apre subito un disco.
    let start = std::env::args_os().nth(1).map(PathBuf::from);
    eframe::run_native(
        "bdking",
        options,
        Box::new(move |_cc| {
            let mut app = App::new();
            if let Some(p) = start {
                app.open(p);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Una traccia come la mostra l'interfaccia.
#[derive(Clone)]
struct UiTrack {
    track: Track,
    codec: Option<Codec>,
}

type AnalysisResult = Arc<Mutex<Option<Result<TitleAnalysis, String>>>>;

struct Analysis {
    progress: Arc<Progress>,
    result: AnalysisResult,
    mode: ScanMode,
}

struct App {
    tools: Vec<Found>,
    disc: Option<Disc>,
    error: Option<String>,
    selected_title: usize,
    tracks: Vec<UiTrack>,
    analysis: Option<Analysis>,
    measured: Option<(TitleAnalysis, ScanMode)>,
    target: Target,
    custom_gb: f64,
    reserve_percent: f64,
    output: Output,
    preset: String,
    two_pass: bool,
    job: Option<Arc<JobState>>,
    job_work_dir: Option<PathBuf>,
    show_all_titles: bool,
}

const PRESETS_X26X: [&str; 4] = ["medium", "slow", "slower", "veryslow"];

impl App {
    fn new() -> Self {
        Self {
            tools: bdr_tools::inventory(),
            disc: None,
            error: None,
            selected_title: 0,
            tracks: Vec::new(),
            analysis: None,
            measured: None,
            target: Target::Bd50,
            custom_gb: 50.0,
            reserve_percent: 1.5,
            output: Output::Iso,
            preset: "slow".into(),
            two_pass: true,
            job: None,
            job_work_dir: None,
            show_all_titles: false,
        }
    }

    fn open(&mut self, path: PathBuf) {
        match Disc::open(&path) {
            Ok(disc) if disc.titles.is_empty() => {
                self.error = Some(format!("Nessuna playlist trovata in {}", path.display()));
                self.disc = None;
            }
            Ok(disc) => {
                let main = disc.main_title().map(|m| m.name.clone());
                self.selected_title = disc
                    .titles
                    .iter()
                    .position(|t| Some(&t.name) == main.as_ref())
                    .unwrap_or(0);
                // Un disco UHD si porta di solito su BD-50, un 1080p su BD-25.
                let uhd = disc
                    .titles
                    .get(self.selected_title)
                    .and_then(|t| t.playlist.streams())
                    .and_then(|s| s.video.first())
                    .is_some_and(|v| v.is_uhd());
                self.target = if uhd { Target::Bd50 } else { Target::Bd25 };
                self.disc = Some(disc);
                self.error = None;
                self.tracks.clear();
                self.select_title(self.selected_title);
            }
            Err(e) => {
                self.error = Some(format!("Impossibile leggere {}: {e}", path.display()));
                self.disc = None;
            }
        }
    }

    fn select_title(&mut self, i: usize) {
        self.selected_title = i;
        self.measured = None;
        self.tracks.clear();
        self.build_tracks(None);
        self.start_analysis(ScanMode::Sampled { samples: 400 });
    }

    fn title(&self) -> Option<&bdr_formats::disc::Title> {
        self.disc.as_ref()?.titles.get(self.selected_title)
    }

    /// Crea l'elenco delle tracce dalla playlist; con le misure aggiunge byte,
    /// layer video extra e flussi non elencati.
    fn build_tracks(&mut self, analysis: Option<&TitleAnalysis>) {
        let Some(t) = self.title() else { return };
        let Some(st) = t.playlist.streams() else {
            self.tracks.clear();
            return;
        };
        let size = |pid: Option<u16>| -> u64 {
            match (analysis, pid) {
                (Some(a), Some(p)) => a.sizes.get(p),
                _ => 0,
            }
        };
        let mut out = Vec::new();
        let mut known = Vec::new();
        if let Some(v) = st.video.first() {
            let mut label = format!(
                "{} {}",
                v.codec.name(),
                bdr_formats::video_format_name(v.video_format.unwrap_or(0))
            );
            if let Some(dr) = v.dynamic_range_name() {
                label.push_str(&format!(" {dr}"));
            }
            out.push(mk(
                v.pid,
                TrackKind::Video,
                label,
                None,
                size(v.pid),
                Some(v.codec),
            ));
            known.extend(v.pid);
        }
        if let Some(a) = analysis {
            for pid in a.extra_video_pids(st.video.first().and_then(|v| v.pid)) {
                out.push(mk(
                    Some(pid),
                    TrackKind::ExtraVideo,
                    "Secondo flusso video (di solito il layer Dolby Vision)".into(),
                    None,
                    a.sizes.get(pid),
                    Some(Codec::Hevc),
                ));
                known.push(pid);
            }
        }
        for (i, s) in st.audio.iter().enumerate() {
            let mut tr = mk(
                s.pid,
                TrackKind::Audio,
                s.codec.name().into(),
                s.language.clone(),
                size(s.pid),
                Some(s.codec),
            );
            // Di default: prima traccia (lingua originale) e italiano.
            tr.track.keep = i == 0 || s.language.as_deref() == Some("ita");
            out.push(tr);
            known.extend(s.pid);
        }
        for s in &st.subtitles {
            let mut tr = mk(
                s.pid,
                TrackKind::Subtitle,
                s.codec.name().into(),
                s.language.clone(),
                size(s.pid),
                Some(s.codec),
            );
            tr.track.keep = s.language.as_deref() == Some("ita");
            out.push(tr);
            known.extend(s.pid);
        }
        if let Some(a) = analysis {
            let is_table = |p: u16| p < 0x1000 || p == 0x1001;
            let unknown = || a.sizes.bytes.iter().filter(|(p, _)| !known.contains(p));
            // Tabelle del flusso (PAT/PMT/PCR): piccole, restano sempre.
            let tables: u64 = unknown()
                .filter(|(p, _)| is_table(**p))
                .map(|(_, b)| b)
                .sum();
            let unused: u64 = unknown()
                .filter(|(p, _)| !is_table(**p))
                .map(|(_, b)| b)
                .sum();
            out.push(mk(
                Some(0),
                TrackKind::Other,
                "Tabelle del flusso".into(),
                None,
                tables,
                None,
            ));
            if unused > 0 {
                let mut t2 = mk(
                    Some(1),
                    TrackKind::Other,
                    "Altri flussi non usati dal film (menu, extra)".into(),
                    None,
                    unused,
                    None,
                );
                t2.track.keep = false;
                out.push(t2);
            }
        }
        // Mantiene le scelte fatte prima che arrivassero le misure.
        for t in &mut out {
            if t.track.kind == TrackKind::Other {
                continue;
            }
            if let Some(old) = self.tracks.iter().find(|o| o.track.pid == t.track.pid) {
                t.track.keep = old.track.keep;
                t.track.convert_kbps = old.track.convert_kbps;
            }
        }
        self.tracks = out;
    }

    fn start_analysis(&mut self, mode: ScanMode) {
        let Some(disc) = self.disc.clone() else {
            return;
        };
        let Some(title) = self.title().cloned() else {
            return;
        };
        if let Some(a) = &self.analysis {
            a.progress.cancel.store(true, Ordering::Relaxed);
        }
        let progress = Arc::new(Progress::default());
        let result: AnalysisResult = Arc::new(Mutex::new(None));
        let (p, r) = (Arc::clone(&progress), Arc::clone(&result));
        std::thread::spawn(move || {
            let res = disc.analyze(&title, mode, &p).map_err(|e| e.to_string());
            *r.lock().unwrap() = Some(res);
        });
        self.analysis = Some(Analysis {
            progress,
            result,
            mode,
        });
    }

    fn poll_analysis(&mut self) {
        let Some(a) = &self.analysis else { return };
        let done = a.result.lock().unwrap().take();
        if let Some(res) = done {
            let mode = a.mode;
            self.analysis = None;
            match res {
                Ok(an) => {
                    self.build_tracks(Some(&an));
                    self.measured = Some((an, mode));
                }
                Err(e) if e.contains("annullata") => {}
                Err(e) => self.error = Some(format!("Analisi non riuscita: {e}")),
            }
        }
    }

    fn fit_input(&self) -> Option<FitInput> {
        self.measured.as_ref()?;
        let t = self.title()?;
        Some(FitInput {
            target: self.target,
            reserve_fraction: self.reserve_percent / 100.0,
            duration_secs: t.playlist.duration_secs(),
            tracks: self.tracks.iter().map(|t| t.track.clone()).collect(),
        })
    }

    fn apply_languages(&mut self, langs: &[&str]) {
        if let Some(input) = self.fit_input() {
            let new = keep_only_languages(&input, langs);
            for (ui, t) in self.tracks.iter_mut().zip(new.tracks) {
                ui.track.keep = t.keep;
            }
        }
    }

    fn start_job(&mut self, report: &FitReport) {
        let out_path = match self.output {
            Output::BdmvFolder => rfd::FileDialog::new()
                .set_title("Cartella di destinazione")
                .pick_folder(),
            Output::Iso => rfd::FileDialog::new()
                .add_filter("Immagine ISO", &["iso"])
                .set_file_name("film.iso")
                .save_file(),
            Output::Mkv => rfd::FileDialog::new()
                .add_filter("Matroska", &["mkv"])
                .set_file_name("film.mkv")
                .save_file(),
        };
        let Some(out_path) = out_path else { return };
        match self.job_spec(report, out_path) {
            Some(spec) => match bdr_job::build_steps(&spec) {
                Ok(steps) => {
                    let _ = std::fs::create_dir_all(&spec.work_dir);
                    self.job = Some(bdr_job::runner::spawn(steps));
                    self.job_work_dir = Some(spec.work_dir);
                }
                Err(e) => self.error = Some(e.to_string()),
            },
            None => self.error = Some("Impossibile preparare il lavoro per questo titolo.".into()),
        }
    }

    fn job_spec(&self, report: &FitReport, out_path: PathBuf) -> Option<JobSpec> {
        let disc = self.disc.as_ref()?;
        let title = self.title()?;
        let video = self
            .tracks
            .iter()
            .find(|t| t.track.kind == TrackKind::Video)?;
        let vcodec = match video.codec {
            Some(Codec::Hevc) => VideoCodec::Hevc,
            Some(Codec::Vc1) => VideoCodec::Vc1,
            Some(Codec::Mpeg2Video) | Some(Codec::Mpeg1Video) => VideoCodec::Mpeg2,
            _ => VideoCodec::Avc,
        };
        let pl_video = title.playlist.streams().and_then(|s| s.video.first());
        let uhd = pl_video.is_some_and(|v| v.is_uhd());
        let fps = pl_video
            .and_then(|v| v.frame_rate)
            .and_then(bdr_formats::frame_rate_str)
            .map(String::from);
        let segments: Vec<bdr_job::Segment> = disc
            .segments(title)
            .into_iter()
            .map(|g| bdr_job::Segment {
                path: g.path,
                in_secs: g.in_secs,
                out_secs: g.out_secs,
            })
            .collect();
        let video_pid = video.track.pid;

        let reencode = match &report.verdict {
            Verdict::Fits { .. } => None,
            Verdict::NeedsReencode { video_kbps, .. } => {
                let encoder = if uhd || vcodec == VideoCodec::Hevc {
                    Encoder::X265
                } else {
                    Encoder::X264
                };
                let hdr = if encoder == Encoder::X265 {
                    probe_hdr(&segments, video_pid)
                } else {
                    None
                };
                Some(Reencode {
                    encoder,
                    video_kbps: *video_kbps,
                    two_pass: self.two_pass,
                    preset: self.preset.clone(),
                    hdr,
                })
            }
            Verdict::Impossible => return None,
        };
        let kept = |kind: TrackKind| {
            self.tracks
                .iter()
                .filter(move |t| t.track.kind == kind && t.track.keep)
        };

        Some(JobSpec {
            playlist: Some(disc.playlist_path(title)),
            segments,
            duration_secs: title.playlist.duration_secs(),
            chapters_secs: title.playlist.chapter_times_secs(),
            video: VideoTrack {
                pid: video_pid,
                codec: vcodec,
                fps,
                uhd,
            },
            extra_video_pids: kept(TrackKind::ExtraVideo).map(|t| t.track.pid).collect(),
            audio: kept(TrackKind::Audio)
                .map(|t| AudioTrack {
                    pid: t.track.pid,
                    codec: audio_codec(t.codec),
                    language: t.track.language.clone(),
                    convert_to_ac3_kbps: t.track.convert_kbps,
                })
                .collect(),
            subtitles: kept(TrackKind::Subtitle)
                .map(|t| SubtitleTrack {
                    pid: t.track.pid,
                    language: t.track.language.clone(),
                })
                .collect(),
            reencode,
            output: self.output,
            work_dir: out_path.parent().unwrap_or(&out_path).join("bdking-temp"),
            out_path,
        })
    }
}

fn mk(
    pid: Option<u16>,
    kind: TrackKind,
    label: String,
    language: Option<String>,
    bytes: u64,
    codec: Option<Codec>,
) -> UiTrack {
    UiTrack {
        track: Track {
            pid: pid.unwrap_or(0),
            kind,
            label,
            language,
            bytes,
            keep: true,
            convert_kbps: None,
        },
        codec,
    }
}

fn audio_codec(c: Option<Codec>) -> AudioCodec {
    match c {
        Some(Codec::Ac3) => AudioCodec::Ac3,
        Some(Codec::Eac3) | Some(Codec::Eac3Secondary) => AudioCodec::Eac3,
        Some(Codec::TrueHd) => AudioCodec::TrueHd,
        Some(Codec::Dts) => AudioCodec::Dts,
        Some(Codec::DtsHdHra) | Some(Codec::DtsHdMa) | Some(Codec::DtsHdSecondary) => {
            AudioCodec::DtsHd
        }
        Some(Codec::Lpcm) => AudioCodec::Lpcm,
        _ => AudioCodec::Other,
    }
}

/// Legge i metadati HDR10 del video con ffprobe (un solo fotogramma).
fn probe_hdr(segments: &[bdr_job::Segment], pid: u16) -> Option<bdr_job::HdrMeta> {
    let ffprobe = bdr_tools::find(Tool::Ffprobe)?;
    let input = segments.first()?.path.to_string_lossy().into_owned();
    let out = std::process::Command::new(ffprobe)
        .args(bdr_job::hdr::ffprobe_args(&input, pid))
        .output()
        .ok()?;
    bdr_job::hdr::parse_ffprobe(&String::from_utf8_lossy(&out.stdout))
}

fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

impl App {
    fn top_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("bdking");
                ui.separator();
                if ui.button("Apri cartella Blu-ray…").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.open(path);
                    }
                }
                if let Some(d) = &self.disc {
                    ui.label(d.root.display().to_string());
                }
            });
            let missing = bdr_tools::missing_required(&self.tools);
            if !missing.is_empty() {
                let names: Vec<_> = missing.iter().map(|t| t.binary()).collect();
                ui.colored_label(
                    space_bar::BAD,
                    format!("Installazione incompleta, mancano: {}", names.join(", ")),
                );
            }
            ui.label(
                egui::RichText::new("bdking lavora solo su dischi non protetti o già in chiaro.")
                    .small()
                    .weak(),
            );
            ui.add_space(4.0);
        });
    }

    fn side_panel(&mut self, ctx: &egui::Context, report: Option<&FitReport>) {
        egui::SidePanel::right("options")
            .min_width(290.0)
            .show(ctx, |ui| {
                ui.heading("Destinazione");
                egui::ComboBox::from_id_salt("target")
                    .selected_text(self.target.label())
                    .show_ui(ui, |ui| {
                        for t in [Target::Bd50, Target::Bd25, Target::Bd9, Target::Bd5] {
                            ui.selectable_value(&mut self.target, t, t.label());
                        }
                        let custom = Target::Custom {
                            bytes: (self.custom_gb * 1e9) as u64,
                        };
                        ui.selectable_value(&mut self.target, custom, "Personalizzata");
                    });
                if let Target::Custom { .. } = self.target {
                    ui.add(
                        egui::DragValue::new(&mut self.custom_gb)
                            .range(1.0..=200.0)
                            .suffix(" GB"),
                    );
                    self.target = Target::Custom {
                        bytes: (self.custom_gb * 1e9) as u64,
                    };
                }
                ui.add(
                    egui::Slider::new(&mut self.reserve_percent, 0.0..=8.0).text("% di margine"),
                );
                ui.separator();
                ui.label("Formato di uscita");
                ui.radio_value(
                    &mut self.output,
                    Output::Iso,
                    "Immagine ISO da masterizzare",
                );
                ui.radio_value(&mut self.output, Output::BdmvFolder, "Cartella BDMV");
                ui.radio_value(
                    &mut self.output,
                    Output::Mkv,
                    "File MKV (solo copia diretta)",
                );
                ui.separator();
                ui.label("Se serve ricodificare");
                egui::ComboBox::from_id_salt("preset")
                    .selected_text(format!("Preset {}", self.preset))
                    .show_ui(ui, |ui| {
                        for p in PRESETS_X26X {
                            ui.selectable_value(&mut self.preset, p.to_string(), p);
                        }
                    });
                ui.checkbox(&mut self.two_pass, "Due passate (dimensione più precisa)");
                ui.separator();

                let running = self
                    .job
                    .as_ref()
                    .is_some_and(|j| j.snapshot().outcome == Outcome::Running);
                let verdict = report.map(|r| &r.verdict);
                let needs_reencode = matches!(verdict, Some(Verdict::NeedsReencode { .. }));
                let can_start = verdict.is_some_and(|v| *v != Verdict::Impossible)
                    && !running
                    && bdr_tools::missing_required(&self.tools).is_empty()
                    && !(self.output == Output::Mkv && needs_reencode);
                let label = if needs_reencode {
                    "Avvia ricodifica"
                } else {
                    "Avvia copia diretta"
                };
                if ui
                    .add_enabled(
                        can_start,
                        egui::Button::new(egui::RichText::new(label).size(16.0)),
                    )
                    .clicked()
                {
                    if let Some(r) = report {
                        self.start_job(r);
                    }
                }

                if let Some(job) = self.job.clone() {
                    let s = job.snapshot();
                    ui.add_space(6.0);
                    ui.label(format!(
                        "Passo {} di {}: {}",
                        s.step_index + 1,
                        s.step_count,
                        s.step_label
                    ));
                    ui.add(egui::ProgressBar::new(s.overall as f32).show_percentage());
                    match &s.outcome {
                        Outcome::Running => {
                            if ui.button("Annulla").clicked() {
                                job.cancel.store(true, Ordering::Relaxed);
                            }
                        }
                        Outcome::Done => {
                            ui.colored_label(space_bar::OK, "Completato.");
                            if let Some(dir) = self.job_work_dir.take() {
                                let _ = std::fs::remove_dir_all(dir);
                            }
                        }
                        Outcome::Cancelled => {
                            ui.label("Annullato.");
                        }
                        Outcome::Failed(e) => {
                            ui.colored_label(space_bar::BAD, e);
                        }
                    }
                    ui.collapsing("Registro", |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(200.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                for l in job.log_tail(200) {
                                    ui.label(egui::RichText::new(l).monospace().small());
                                }
                            });
                    });
                }

                ui.separator();
                ui.collapsing("Strumenti installati", |ui| {
                    for f in &self.tools {
                        let state = match &f.path {
                            Some(p) => p.display().to_string(),
                            None if f.tool.is_gpu_encoder() => "non presente (facoltativo)".into(),
                            None => "MANCANTE".into(),
                        };
                        ui.label(format!("{}: {state}", f.tool.binary()));
                    }
                });
            });
    }

    fn central_panel(&mut self, ctx: &egui::Context, report: Option<&FitReport>) {
        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(space_bar::BAD, e);
            }
            let Some(disc) = &self.disc else {
                ui.centered_and_justified(|ui| {
                    ui.label("Apri una cartella che contiene BDMV per iniziare.");
                });
                return;
            };

            let mut clicked = None;
            let candidates = disc.titles.iter().filter(|t| t.is_candidate()).count();
            egui::CollapsingHeader::new(format!(
                "Scegli il titolo: {candidates} possibili film su {} playlist",
                disc.titles.len()
            ))
            .default_open(true)
            .show(ui, |ui| {
                if candidates > 1 {
                    ui.label(
                        egui::RichText::new(
                            "Molti dischi contengono playlist \"esca\". Quella con ★ è la più probabile: \
                             se le lingue o la durata non tornano, scegline un'altra.",
                        )
                        .small()
                        .weak(),
                    );
                }
                ui.checkbox(&mut self.show_all_titles, "Mostra anche menu, trailer ed extra");
                egui::ScrollArea::vertical().id_salt("titles").max_height(190.0).show(ui, |ui| {
                    egui::Grid::new("titles_grid").striped(true).num_columns(6).show(ui, |ui| {
                        ui.strong("Playlist");
                        ui.strong("Durata");
                        ui.strong("Pezzi");
                        ui.strong("Spazio");
                        ui.strong("Audio");
                        ui.strong("Sottotitoli");
                        ui.end_row();
                        for (i, t) in disc.titles.iter().enumerate() {
                            if !self.show_all_titles && !t.is_candidate() && i != self.selected_title {
                                continue;
                            }
                            let star = if i == 0 && t.is_candidate() { "★ " } else { "" };
                            if ui
                                .selectable_label(i == self.selected_title, format!("{star}{}", t.name))
                                .clicked()
                            {
                                clicked = Some(i);
                            }
                            ui.label(fmt_duration(t.playlist.duration_secs()));
                            let pieces = t.playlist.items.len().to_string();
                            if t.repeats_clips {
                                ui.label(pieces + " (ripete clip)")
                                    .on_hover_text("Lo stesso clip compare più volte: tipico delle playlist esca.");
                            } else {
                                ui.label(pieces);
                            }
                            ui.label(space_bar::gb(t.size_bytes));
                            ui.label(t.audio_languages.join(", "));
                            ui.label(t.subtitle_count.to_string());
                            ui.end_row();
                        }
                    });
                });
            });
            if let Some(i) = clicked {
                self.select_title(i);
            }

            ui.add_space(6.0);
            if let Some(a) = &self.analysis {
                let done = a.progress.done.load(Ordering::Relaxed) as f32;
                let total = a.progress.total.load(Ordering::Relaxed).max(1) as f32;
                ui.label("Misuro lo spazio occupato da ogni traccia…");
                ui.add(egui::ProgressBar::new(done / total).show_percentage());
            } else if let Some(r) = report {
                let label = self.target.label();
                space_bar::verdict(ui, r, &label);
                ui.add_space(8.0);
                space_bar::show(ui, r, &label);
                ui.horizontal(|ui| {
                    if let Some((_, ScanMode::Sampled { .. })) = &self.measured {
                        ui.label(
                            egui::RichText::new("Stima rapida su campioni del disco.")
                                .small()
                                .weak(),
                        );
                        if ui.small_button("Misura precisa").clicked() {
                            self.start_analysis(ScanMode::Full);
                        }
                    } else {
                        ui.label(egui::RichText::new("Misura precisa.").small().weak());
                    }
                });
                // Suggerimento: quanto si risparmia tenendo solo italiano + originale.
                if let Some(input) = self.fit_input() {
                    let only_ita = fit(&keep_only_languages(&input, &["ita"]));
                    if only_ita.remux_bytes + r.remux_bytes / 200 < r.remux_bytes {
                        let fits_now = matches!(only_ita.verdict, Verdict::Fits { .. });
                        let msg = format!(
                            "Tenendo solo italiano e lingua originale risparmi {}{}",
                            space_bar::gb(r.remux_bytes - only_ita.remux_bytes),
                            if fits_now {
                                ": così entra senza ricodifica."
                            } else {
                                "."
                            }
                        );
                        ui.horizontal(|ui| {
                            ui.label(msg);
                            if ui.button("Applica").clicked() {
                                self.apply_languages(&["ita"]);
                            }
                        });
                    }
                    // Suggerimento: convertire l'audio HD tenuto in Dolby Digital.
                    let mut converted = input.clone();
                    for (t, ui_t) in converted.tracks.iter_mut().zip(&self.tracks) {
                        if t.keep
                            && t.convert_kbps.is_none()
                            && ui_t.codec.is_some_and(|c| c.is_hd_audio())
                        {
                            t.convert_kbps = Some(640);
                        }
                    }
                    let conv = fit(&converted);
                    if conv.remux_bytes + r.remux_bytes / 200 < r.remux_bytes {
                        let fits_now = matches!(conv.verdict, Verdict::Fits { .. });
                        let msg = format!(
                            "Convertendo l'audio HD tenuto in Dolby Digital 640k risparmi {}{}",
                            space_bar::gb(r.remux_bytes - conv.remux_bytes),
                            if fits_now {
                                ": così entra senza ricodifica."
                            } else {
                                "."
                            }
                        );
                        ui.horizontal(|ui| {
                            ui.label(msg);
                            if ui.button("Applica").clicked() {
                                for (ui_t, t) in self.tracks.iter_mut().zip(&converted.tracks) {
                                    ui_t.track.convert_kbps = t.convert_kbps;
                                }
                            }
                        });
                    }
                }
            }

            ui.separator();
            ui.heading("Tracce");
            let total = report.map(|r| r.original_bytes).unwrap_or(0).max(1);
            egui::ScrollArea::vertical()
                .id_salt("tracks")
                .show(ui, |ui| {
                    egui::Grid::new("tracks_grid")
                        .striped(true)
                        .num_columns(6)
                        .show(ui, |ui| {
                            ui.strong("Tieni");
                            ui.strong("Tipo");
                            ui.strong("Lingua");
                            ui.strong("Formato");
                            ui.strong("Spazio");
                            ui.strong("Opzioni");
                            ui.end_row();
                            for t in &mut self.tracks {
                                let hd = t.codec.is_some_and(|c| c.is_hd_audio());
                                let tr = &mut t.track;
                                let fixed = tr.kind == TrackKind::Video
                                    || (tr.kind == TrackKind::Other && tr.pid == 0);
                                ui.add_enabled(!fixed, egui::Checkbox::without_text(&mut tr.keep));
                                let (kind, color) = match tr.kind {
                                    TrackKind::Video | TrackKind::ExtraVideo => {
                                        ("Video", space_bar::VIDEO)
                                    }
                                    TrackKind::Audio => ("Audio", space_bar::AUDIO),
                                    TrackKind::Subtitle => ("Sottotitoli", space_bar::SUBS),
                                    TrackKind::Other => ("Altro", space_bar::OTHER),
                                };
                                ui.colored_label(color, kind);
                                ui.label(tr.language.clone().unwrap_or_default());
                                ui.label(&tr.label);
                                if tr.bytes > 0 {
                                    ui.label(format!(
                                        "{} ({:.0}%)",
                                        space_bar::gb(tr.bytes),
                                        tr.bytes as f64 * 100.0 / total as f64
                                    ));
                                } else {
                                    ui.label("…");
                                }
                                if tr.kind == TrackKind::Audio && hd {
                                    let mut conv = tr.convert_kbps.is_some();
                                    let cb = egui::Checkbox::new(
                                        &mut conv,
                                        "Converti in Dolby Digital 640k",
                                    );
                                    if ui.add_enabled(tr.keep, cb).changed() {
                                        tr.convert_kbps = conv.then_some(640);
                                    }
                                } else {
                                    ui.label("");
                                }
                                ui.end_row();
                            }
                        });
                });
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_analysis();
        let job_running = self
            .job
            .as_ref()
            .is_some_and(|j| j.snapshot().outcome == Outcome::Running);
        if self.analysis.is_some() || job_running {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        self.top_panel(ctx);
        let report = self.fit_input().map(|i| fit(&i));
        self.side_panel(ctx, report.as_ref());
        self.central_panel(ctx, report.as_ref());
    }
}
