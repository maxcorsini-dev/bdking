//! Da un file MKV a un disco: apertura del file, scelta delle tracce e lavoro.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bdr_formats::mkv::MkvTrackType;
use bdr_formats::ts::Progress;
use bdr_formats::Codec;
use bdr_job::mkv::{
    disc_bytes, rendered_subtitle_bytes, structure_bytes, MkvChoices, MkvInfo, Severity,
    SubtitleKind,
};
use bdr_job::{Encoder, Reencode, VideoTrack};
use bdr_plan::fit::{FitReport, TrackKind, Verdict};
use eframe::egui;

use crate::{
    fmt_duration, mk, settings, space_bar, App, QueueItem, QueueStatus, Tab, UiTrack, Work,
};

type Sizes = BTreeMap<u64, u64>;
type ScanResult = Arc<Mutex<Option<Result<Sizes, String>>>>;

struct Scan {
    progress: Arc<Progress>,
    result: ScanResult,
}

/// File MKV aperto.
pub(crate) struct MkvFile {
    pub info: MkvInfo,
    /// Byte di ogni traccia nel file; `None` finché non sono misurati.
    sizes: Option<Sizes>,
    scan: Option<Scan>,
    /// Ricodifica anche se il video si potrebbe copiare.
    pub force_reencode: bool,
}

impl Drop for MkvFile {
    fn drop(&mut self) {
        if let Some(s) = &self.scan {
            s.progress.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl MkvFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        let info = MkvInfo::open(path)?;
        let sizes = info.sizes.clone();
        let scan = sizes.is_none().then(|| {
            let progress = Arc::new(Progress::default());
            let result: ScanResult = Arc::default();
            let (p, r, path) = (
                Arc::clone(&progress),
                Arc::clone(&result),
                path.to_path_buf(),
            );
            std::thread::spawn(move || {
                let res = bdr_formats::mkv::scan_sizes(&path, &p).map_err(|e| e.to_string());
                *r.lock().unwrap() = Some(res);
            });
            Scan { progress, result }
        });
        Ok(Self {
            info,
            sizes,
            scan,
            force_reencode: false,
        })
    }

    pub fn is_measured(&self) -> bool {
        self.sizes.is_some()
    }

    pub fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    fn size(&self, number: u16) -> u64 {
        self.sizes
            .as_ref()
            .and_then(|s| s.get(&u64::from(number)))
            .copied()
            .unwrap_or(0)
    }

    pub fn is_blocked(&self) -> bool {
        self.info
            .video
            .issues()
            .iter()
            .any(|i| i.severity == Severity::Blocked)
    }

    /// Nome del file senza estensione, per proporre quello del risultato.
    pub fn name(&self) -> String {
        self.info
            .path
            .file_stem()
            .map(|n| crate::safe_name(&n.to_string_lossy()))
            .unwrap_or_else(|| "film".into())
    }
}

pub(crate) fn is_mkv(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mkv"))
}

/// Finestra per scegliere il file.
pub(crate) fn pick_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("File MKV da trasformare in Blu-ray")
        .add_filter("Matroska", &["mkv"])
        .pick_file()
}

fn with_title(name: &str, title: Option<&String>) -> String {
    match title {
        Some(t) => format!("{name} ({t})"),
        None => name.to_string(),
    }
}

impl App {
    pub(crate) fn open_mkv(&mut self, path: &Path) {
        self.close_source();
        match MkvFile::open(path) {
            Ok(m) => {
                self.mkv = Some(m);
                self.error = None;
                self.notice = None;
                self.tab = Tab::Disc;
                if self.settings.output == bdr_job::Output::Mkv {
                    self.settings.output = bdr_job::Output::Iso;
                }
                self.build_mkv_tracks();
                self.mkv_measured();
            }
            Err(e) => {
                self.pending_choices = None;
                self.error = Some(format!("Impossibile leggere {}: {e}", path.display()));
            }
        }
    }

    pub(crate) fn poll_mkv(&mut self) {
        let Some(m) = &mut self.mkv else { return };
        let done = m
            .scan
            .as_ref()
            .and_then(|s| s.result.lock().unwrap().take());
        match done {
            Some(Ok(sizes)) => {
                m.scan = None;
                m.sizes = Some(sizes);
                self.build_mkv_tracks();
                self.mkv_measured();
            }
            Some(Err(e)) => {
                m.scan = None;
                self.error = Some(format!("Analisi non riuscita: {e}"));
            }
            None => {}
        }
    }

    fn mkv_measured(&mut self) {
        if !self.mkv.as_ref().is_some_and(MkvFile::is_measured) {
            return;
        }
        // Le scelte di un progetto valgono più della conversione automatica.
        if self.pending_choices.take().is_none() && self.settings.auto_convert_hd_audio {
            self.auto_convert_audio();
        }
    }

    /// Elenco delle tracce del file, con le scelte già fatte se ce ne sono.
    pub(crate) fn build_mkv_tracks(&mut self) {
        let Some(m) = &self.mkv else { return };
        let (info, s) = (&m.info, &self.settings);
        let v = &info.video;
        let mut out = vec![mk(
            Some(v.number),
            TrackKind::Video,
            format!(
                "{} {}x{}, {:.3} fps{}",
                v.codec_name(),
                v.width,
                v.height,
                v.fps,
                if v.hdr.is_some() { ", HDR" } else { "" }
            ),
            None,
            disc_bytes(MkvTrackType::Video, m.size(v.number)),
            Some(match v.codec.as_str() {
                "hevc" => Codec::Hevc,
                _ => Codec::Avc,
            }),
        )];

        let langs: Vec<_> = info.audio.iter().map(|a| a.language.clone()).collect();
        let mut keep = settings::pick_tracks(
            &langs,
            &s.audio_langs,
            s.keep_original_audio,
            s.one_audio_per_lang,
        );
        // Un film muto non lo vuole nessuno: se le lingue non tornano, la prima.
        if !keep.contains(&true) {
            keep.iter_mut().take(1).for_each(|k| *k = true);
        }
        for (a, keep) in info.audio.iter().zip(keep) {
            let mut size = m.size(a.number);
            if size > 0 {
                size += a.core_bytes(info.duration_secs);
            }
            let mut t = mk(
                Some(a.number),
                TrackKind::Audio,
                with_title(&a.codec_name(), a.title.as_ref()),
                a.language.clone(),
                disc_bytes(MkvTrackType::Audio, size),
                a.disc_codec,
            );
            t.track.keep = keep;
            t.must_convert = a.must_convert();
            t.better_converted = a.better_converted();
            t.ac3_kbps = Some(a.ac3_kbps(s.ac3_kbps));
            if t.must_convert || t.better_converted {
                t.track.convert_kbps = t.ac3_kbps;
            }
            out.push(t);
        }

        // I sottotitoli forzati si scelgono a parte: non sostituiscono quelli completi.
        for forced in [false, true] {
            let subs: Vec<_> = info
                .subtitles
                .iter()
                .filter(|t| t.forced == forced && t.kind != SubtitleKind::Unsupported)
                .collect();
            let langs: Vec<_> = subs.iter().map(|t| t.language.clone()).collect();
            let keep = settings::pick_tracks(&langs, &s.sub_langs, false, s.one_sub_per_lang);
            for (t, keep) in subs.into_iter().zip(keep) {
                let name = if forced {
                    format!("{}, forzati", t.codec_name())
                } else {
                    t.codec_name().to_string()
                };
                let bytes = match t.kind {
                    SubtitleKind::Pgs => disc_bytes(MkvTrackType::Subtitle, m.size(t.number)),
                    _ => rendered_subtitle_bytes(info.duration_secs),
                };
                let mut u = mk(
                    Some(t.number),
                    TrackKind::Subtitle,
                    with_title(&name, t.title.as_ref()),
                    t.language.clone(),
                    if m.is_measured() { bytes } else { 0 },
                    Some(Codec::PresentationGraphics),
                );
                u.track.keep = keep;
                u.forced = forced;
                out.push(u);
            }
        }
        // Zero non è mai un numero di traccia valido.
        out.push(mk(
            Some(0),
            TrackKind::Other,
            "Struttura del disco".into(),
            None,
            structure_bytes(info.duration_secs),
            None,
        ));
        for t in &mut out {
            let old = self.tracks.iter().find(|o| o.track.pid == t.track.pid);
            if let Some(old) = old {
                t.track.keep = old.track.keep;
                t.track.convert_kbps = old.track.convert_kbps;
            }
            let choices = self.pending_choices.iter().flatten();
            if let Some(c) = choices.into_iter().find(|c| c.pid == t.track.pid) {
                t.track.keep = c.keep;
                t.track.convert_kbps = c.convert_kbps;
            }
            if t.must_convert && t.track.convert_kbps.is_none() {
                t.track.convert_kbps = t.ac3_kbps;
            }
        }
        self.tracks = out;
    }

    fn mkv_choices(&self, m: &MkvFile, report: &FitReport, out_path: PathBuf) -> MkvChoices {
        let s = &self.settings;
        let base = s
            .work_dir
            .clone()
            .unwrap_or_else(|| out_path.parent().unwrap_or(&out_path).to_path_buf());
        MkvChoices {
            audio: self
                .kept_audio()
                .into_iter()
                .map(|t| (t.track.pid, t.track.convert_kbps))
                .collect(),
            subtitles: self
                .kept(TrackKind::Subtitle)
                .map(|t| t.track.pid)
                .collect(),
            start_subtitle: self.start_subtitle(),
            fits: matches!(report.verdict, Verdict::Fits { .. }),
            available_kbps: report.available_video_kbps(m.info.duration_secs),
            force_reencode: m.force_reencode,
            gpu: s.encoder.gpu_encoder(),
            two_pass: s.two_pass,
            quality: s.quality,
            resize_720: s.resize_720,
            output: s.output,
            work_dir: base.join(format!("bdking-temp-{}", m.name())),
            out_path,
        }
    }

    /// Ricodifica prevista per il file aperto, se serve.
    pub(crate) fn mkv_reencode(&self, report: &FitReport) -> Option<(VideoTrack, Reencode)> {
        let m = self.mkv.as_ref()?;
        if report.verdict == Verdict::Impossible {
            return None;
        }
        let c = self.mkv_choices(m, report, PathBuf::new());
        m.info.plan_reencode(&c, m.size(m.info.video.number))
    }

    pub(crate) fn enqueue_mkv(&mut self, report: &FitReport) -> bool {
        let Some(out_path) = self.pick_output() else {
            return false;
        };
        let Some(m) = &self.mkv else { return false };
        let choices = self.mkv_choices(m, report, out_path);
        let steps = m
            .info
            .job(&choices, m.size(m.info.video.number))
            .and_then(|spec| {
                if let Some(r) = &spec.reencode {
                    crate::check_encoder(r.encoder)?;
                }
                let detail = match &spec.reencode {
                    Some(r) => format!(
                        "Ricodifica con {} a {:.1} Mbit/s, {}",
                        r.encoder.name(),
                        f64::from(r.video_kbps) / 1000.0,
                        self.target().label()
                    ),
                    None => format!("Copia diretta, {}", self.target().label()),
                };
                let steps = bdr_job::build_steps(&spec).map_err(|e| e.to_string())?;
                Ok((spec, steps, detail))
            });
        match steps {
            Ok((spec, steps, detail)) => {
                self.queue.push(QueueItem {
                    name: format!("{} (MKV)", m.name()),
                    detail,
                    work: Work::Steps(steps),
                    work_dir: Some(spec.work_dir),
                    out_path: spec.out_path,
                    status: QueueStatus::Waiting,
                });
                true
            }
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    pub(crate) fn mkv_tab(&mut self, ui: &mut egui::Ui, report: Option<&FitReport>) {
        let plan = report.and_then(|r| self.mkv_reencode(r));
        let label = self.target().label();
        let Some(m) = &mut self.mkv else { return };
        let name = m
            .info
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        ui.label(egui::RichText::new(name).size(16.0).strong());
        ui.label(format!(
            "{}, {}, {}. Il disco parte subito con il film, senza menu.",
            fmt_duration(m.info.duration_secs),
            space_bar::gb(m.info.file_bytes),
            match m.info.chapters_secs.len() {
                1 => "1 capitolo".to_string(),
                n => format!("{n} capitoli"),
            }
        ));
        let excluded: Vec<&str> = m
            .info
            .subtitles
            .iter()
            .filter(|t| t.kind == SubtitleKind::Unsupported)
            .map(|t| t.codec_name())
            .collect();
        if !excluded.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "Sottotitoli esclusi perché in un formato non convertibile: {}.",
                    excluded.join(", ")
                ))
                .weak(),
            );
        }
        ui.add_space(6.0);

        let issues = m.info.video.issues();
        let list = |s: Severity| {
            issues
                .iter()
                .filter(|i| i.severity == s)
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>()
        };
        if let Some(s) = &m.scan {
            let done = s.progress.done.load(Ordering::Relaxed) as f32;
            let total = s.progress.total.load(Ordering::Relaxed).max(1) as f32;
            ui.label("Misuro lo spazio occupato da ogni traccia…");
            ui.add(egui::ProgressBar::new(done / total).show_percentage());
        } else if m.is_blocked() {
            space_bar::message(
                ui,
                space_bar::BAD,
                "Non si può creare un disco da questo file",
                &list(Severity::Blocked).join(" "),
            );
        } else if let Some(r) = report {
            let reasons = list(Severity::Reencode);
            let becomes = plan.map(|(v, p)| {
                format!(
                    "Il video diventa {} a {:.1} Mbit/s con {}.",
                    if bdr_job::output_is_hevc(&p, &v) {
                        "H.265"
                    } else {
                        "H.264"
                    },
                    f64::from(p.video_kbps) / 1000.0,
                    p.encoder.name()
                )
            });
            match (&r.verdict, becomes) {
                (Verdict::Fits { .. }, Some(becomes)) => {
                    let why = if reasons.is_empty() {
                        "Hai chiesto la massima compatibilità.".to_string()
                    } else {
                        reasons.join(" ")
                    };
                    space_bar::message(
                        ui,
                        space_bar::WARN,
                        "Serve ricodificare il video",
                        &format!("{why} {becomes}"),
                    );
                }
                (_, becomes) => {
                    space_bar::verdict(ui, r, &label);
                    if let Some(b) = becomes {
                        ui.label(b);
                    }
                }
            }
            ui.add_space(6.0);
            space_bar::show(ui, r, &label);
        }
        if !m.is_blocked() && reencode_is_a_choice(&issues) {
            for a in list(Severity::Advice) {
                ui.colored_label(space_bar::WARN, format!("Attenzione: {a}"));
            }
            ui.checkbox(
                &mut m.force_reencode,
                "Ricodifica il video per la massima compatibilità con i lettori da tavolo",
            );
        }
        if let Some(r) = report {
            self.suggestions(ui, r);
        }
        self.track_list(ui, report);
    }
}

/// Se il video va ricodificato comunque, gli avvisi non servono più.
fn reencode_is_a_choice(issues: &[bdr_job::mkv::Issue]) -> bool {
    !issues.is_empty() && issues.iter().all(|i| i.severity == Severity::Advice)
}

impl settings::EncoderChoice {
    fn gpu_encoder(self) -> Option<Encoder> {
        match self {
            Self::X26x => None,
            Self::NvEnc => Some(Encoder::NvEnc),
            Self::QsvEnc => Some(Encoder::QsvEnc),
            Self::VceEnc => Some(Encoder::VceEnc),
        }
    }
}

/// Opzioni della colonna a destra di una traccia audio che viene da un MKV.
pub(crate) fn conversion_option(ui: &mut egui::Ui, t: &mut UiTrack) {
    let kbps = t.ac3_kbps.unwrap_or(640);
    if t.must_convert {
        ui.label(format!("Diventa Dolby Digital {kbps}k"))
            .on_hover_text("Il Blu-ray non accetta questa traccia così com'è.");
        return;
    }
    let mut on = t.track.convert_kbps.is_some();
    let cb = egui::Checkbox::new(&mut on, format!("Converti in Dolby Digital {kbps}k"));
    let r = ui.add_enabled(t.track.keep, cb);
    if r.changed() {
        t.track.convert_kbps = on.then_some(kbps);
    }
    if t.better_converted {
        r.on_hover_text(
            "Negli MKV questo formato di solito non ha la parte Dolby Digital che i Blu-ray \
             richiedono: senza conversione alcuni lettori possono restare muti.",
        );
    }
}
