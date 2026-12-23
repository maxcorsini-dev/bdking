//! bdking: interfaccia grafica.
//!
//! Flusso: apri una cartella Blu-ray in chiaro o un file MKV, scegli il titolo, bdking misura
//! quanto pesa ogni traccia e mostra con una barra se il risultato entra nel
//! supporto scelto con una copia diretta o se serve ricodificare il video.
//! I lavori passano da una coda, così se ne possono preparare più di uno.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod full_disc;
mod mkv;
mod panels;
mod settings;
mod space_bar;
mod system;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bdr_formats::disc::{Disc, TitleAnalysis};
use bdr_formats::edit::Removed;
use bdr_formats::ts::{Progress, ScanMode};
use bdr_formats::Codec;
use bdr_job::full_disc::FullDiscSpec;
use bdr_job::runner::{JobState, Outcome};
use bdr_job::{
    AudioCodec, AudioTrack, Encoder, JobSpec, Output, Reencode, Step, SubtitleTrack, VideoCodec,
    VideoTrack,
};
use bdr_plan::fit::{fit, keep_only_languages, FitInput, FitReport, Track, TrackKind, Verdict};
use bdr_plan::Target;
use bdr_tools::{Found, Tool};
use eframe::egui;
use full_disc::FullDisc;
use mkv::MkvFile;
use settings::{EncoderChoice, Mode, Project, Settings, StartSubtitle, TrackChoice};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("bdking")
            .with_inner_size([1150.0, 820.0])
            .with_min_inner_size([860.0, 600.0]),
        ..Default::default()
    };
    // `bdking <cartella o file.mkv>` apre subito una sorgente, `bdking <file.bdking>` un progetto.
    let start = std::env::args_os().nth(1).map(PathBuf::from);
    eframe::run_native(
        "bdking",
        options,
        Box::new(move |_cc| {
            let mut app = App::new();
            if let Some(p) = start {
                if p.extension().is_some_and(|e| e == "bdking") {
                    app.open_project(&p);
                } else {
                    app.open(p);
                }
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
    /// Audio che il Blu-ray non accetta così com'è.
    must_convert: bool,
    /// Audio accettato, ma più sicuro se convertito.
    better_converted: bool,
    /// Velocità del Dolby Digital adatta a questa traccia (solo da MKV).
    ac3_kbps: Option<u32>,
    /// Sottotitoli forzati: traducono solo scritte e battute in altre lingue.
    forced: bool,
}

type AnalysisResult = Arc<Mutex<Option<Result<TitleAnalysis, String>>>>;

struct Analysis {
    progress: Arc<Progress>,
    result: AnalysisResult,
    mode: ScanMode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Disc,
    Log,
    Queue,
}

#[derive(Clone, PartialEq)]
enum QueueStatus {
    Waiting,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

/// Cosa eseguire: programmi esterni in sequenza o la copia del disco completo.
enum Work {
    Steps(Vec<Step>),
    FullDisc(Box<FullDiscSpec>),
}

/// Un lavoro pronto nella coda.
struct QueueItem {
    name: String,
    detail: String,
    work: Work,
    /// Cartella temporanea, se il lavoro ne usa una.
    work_dir: Option<PathBuf>,
    out_path: PathBuf,
    status: QueueStatus,
}

struct App {
    tools: Vec<Found>,
    disc: Option<Disc>,
    /// File MKV aperto al posto di un disco.
    mkv: Option<MkvFile>,
    error: Option<String>,
    notice: Option<String>,
    selected_title: usize,
    tracks: Vec<UiTrack>,
    analysis: Option<Analysis>,
    measured: Option<(TitleAnalysis, ScanMode)>,
    /// Stato della modalità "disco completo", letto quando serve.
    full: Option<FullDisc>,
    /// Tracce tolte dal progetto aperto, da applicare quando il disco è letto.
    pending_removed: Option<Removed>,
    /// Traccia audio scelta a mano per l'avvio del film.
    default_audio: Option<u16>,
    /// Sottotitoli da mostrare all'avvio del film.
    start_subtitle: StartSubtitle,
    /// Scelte del progetto aperto, da applicare quando arrivano le tracce.
    pending_choices: Option<Vec<TrackChoice>>,
    settings: Settings,
    saved_settings: Settings,
    /// Copia delle impostazioni mentre la finestra Impostazioni è aperta.
    settings_draft: Option<Settings>,
    show_all_titles: bool,
    show_about: bool,
    show_guide: bool,
    tab: Tab,
    queue: Vec<QueueItem>,
    running: Option<usize>,
    run_queue: bool,
    /// Almeno un lavoro è finito dall'ultimo avvio della coda.
    ran_any: bool,
    job: Option<Arc<JobState>>,
    shutdown_after: bool,
    log: Vec<String>,
}

impl App {
    fn new() -> Self {
        let settings = Settings::load();
        Self {
            tools: bdr_tools::inventory(),
            disc: None,
            mkv: None,
            error: None,
            notice: None,
            selected_title: 0,
            tracks: Vec::new(),
            analysis: None,
            measured: None,
            full: None,
            pending_removed: None,
            pending_choices: None,
            default_audio: None,
            start_subtitle: StartSubtitle::Auto,
            saved_settings: settings.clone(),
            settings,
            settings_draft: None,
            show_all_titles: false,
            show_about: false,
            show_guide: false,
            tab: Tab::Disc,
            queue: Vec::new(),
            running: None,
            run_queue: false,
            ran_any: false,
            job: None,
            shutdown_after: false,
            log: Vec::new(),
        }
    }

    /// Chiude il disco o il file aperto.
    fn close_source(&mut self) {
        if let Some(a) = self.analysis.take() {
            a.progress.cancel.store(true, Ordering::Relaxed);
        }
        self.disc = None;
        self.mkv = None;
        self.full = None;
        self.measured = None;
        self.default_audio = None;
        self.start_subtitle = StartSubtitle::Auto;
        self.tracks.clear();
    }

    /// Traccia audio con cui parte il film: quella scelta, se è ancora tenuta,
    /// altrimenti quella nella lingua preferita.
    fn default_audio(&self) -> Option<u16> {
        let kept: Vec<_> = self.kept(TrackKind::Audio).collect();
        if let Some(p) = self.default_audio {
            if kept.iter().any(|t| t.track.pid == p) {
                return Some(p);
            }
        }
        let langs: Vec<_> = kept.iter().map(|t| t.track.language.clone()).collect();
        let i = settings::pick_default(&langs, &self.settings.audio_langs)?;
        Some(kept[i].track.pid)
    }

    /// Sottotitoli con cui parte il film, se ce ne sono.
    fn start_subtitle(&self) -> Option<u16> {
        let audio = self.default_audio();
        let audio = self.tracks.iter().find(|t| Some(t.track.pid) == audio);
        let kept: Vec<_> = self
            .kept(TrackKind::Subtitle)
            .map(|t| (t.track.pid, t.track.language.as_deref(), t.forced))
            .collect();
        self.start_subtitle
            .pick(&kept, audio.and_then(|t| t.track.language.as_deref()))
    }

    fn kept(&self, kind: TrackKind) -> impl Iterator<Item = &UiTrack> {
        self.tracks
            .iter()
            .filter(move |t| t.track.kind == kind && t.track.keep)
    }

    /// Audio da mettere nel risultato, con quello predefinito per primo.
    fn kept_audio(&self) -> Vec<&UiTrack> {
        let first = self.default_audio();
        let mut v: Vec<_> = self.kept(TrackKind::Audio).collect();
        v.sort_by_key(|t| Some(t.track.pid) != first);
        v
    }

    /// Cosa si copia: da un MKV c'è solo il film.
    fn mode(&self) -> Mode {
        if self.mkv.is_some() {
            Mode::Movie
        } else {
            self.settings.mode
        }
    }

    /// Nome del disco o del file aperto.
    fn source_name(&self) -> String {
        match (&self.mkv, &self.disc) {
            (Some(m), _) => m.name(),
            (None, Some(d)) => disc_name(&d.root),
            (None, None) => "film".into(),
        }
    }

    fn open(&mut self, path: PathBuf) {
        if mkv::is_mkv(&path) && path.is_file() {
            self.open_mkv(&path);
            return;
        }
        self.mkv = None;
        // Accetta sia la cartella del disco sia la cartella BDMV.
        let path = if path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("BDMV"))
        {
            path.parent().map(Path::to_path_buf).unwrap_or(path)
        } else {
            path
        };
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
                self.disc = Some(disc);
                self.error = None;
                self.notice = None;
                self.tracks.clear();
                self.tab = Tab::Disc;
                self.full = None;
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
        self.default_audio = None;
        self.start_subtitle = StartSubtitle::Auto;
        if let Some(a) = self.analysis.take() {
            a.progress.cancel.store(true, Ordering::Relaxed);
        }
        self.measured = None;
        self.tracks.clear();
        self.build_tracks(None);
        self.measure_for_mode();
    }

    /// Avvia la misura che serve alla modalità scelta, se manca.
    fn measure_for_mode(&mut self) {
        match self.settings.mode {
            Mode::Movie => {
                if self.measured.is_none() && self.analysis.is_none() {
                    self.start_analysis(ScanMode::Sampled { samples: 400 });
                }
            }
            Mode::FullDisc => {
                if let Some(a) = self.analysis.take() {
                    a.progress.cancel.store(true, Ordering::Relaxed);
                }
                if self.full.is_none() {
                    if let Some(disc) = &self.disc {
                        let removed = self.pending_removed.take().unwrap_or_default();
                        self.full = Some(FullDisc::load(disc, removed));
                    }
                }
            }
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.settings.mode = mode;
        if mode == Mode::FullDisc && self.settings.output == Output::Mkv {
            self.settings.output = Output::Iso;
        }
        if self.disc.is_some() {
            self.measure_for_mode();
        }
    }

    fn title(&self) -> Option<&bdr_formats::disc::Title> {
        self.disc.as_ref()?.titles.get(self.selected_title)
    }

    fn target(&self) -> Target {
        match self.settings.target {
            Target::Custom { .. } => self.settings.custom_target(),
            t => t,
        }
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
        let s = &self.settings;
        let audio_langs: Vec<Option<String>> =
            st.audio.iter().map(|a| a.language.clone()).collect();
        let sub_langs: Vec<Option<String>> =
            st.subtitles.iter().map(|a| a.language.clone()).collect();
        let keep_audio = settings::pick_tracks(
            &audio_langs,
            &s.audio_langs,
            s.keep_original_audio,
            s.one_audio_per_lang,
        );
        let keep_subs = settings::pick_tracks(&sub_langs, &s.sub_langs, false, s.one_sub_per_lang);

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
            tr.track.keep = keep_audio[i];
            out.push(tr);
            known.extend(s.pid);
        }
        for (i, s) in st.subtitles.iter().enumerate() {
            let mut tr = mk(
                s.pid,
                TrackKind::Subtitle,
                s.codec.name().into(),
                s.language.clone(),
                size(s.pid),
                Some(s.codec),
            );
            tr.track.keep = keep_subs[i];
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
        // Scelte salvate nel progetto.
        if let Some(choices) = &self.pending_choices {
            for t in &mut out {
                if let Some(c) = choices.iter().find(|c| c.pid == t.track.pid) {
                    t.track.keep = c.keep;
                    t.track.convert_kbps = c.convert_kbps;
                }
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
                    let first = self.measured.is_none();
                    self.build_tracks(Some(&an));
                    self.pending_choices = None;
                    self.measured = Some((an, mode));
                    if first && self.settings.auto_convert_hd_audio {
                        self.auto_convert_audio();
                    }
                }
                Err(e) if e.contains("annullata") => {}
                Err(e) => self.error = Some(format!("Analisi non riuscita: {e}")),
            }
        }
    }

    /// Converte l'audio HD tenuto in Dolby Digital solo se così si evita la ricodifica.
    fn auto_convert_audio(&mut self) {
        let Some(input) = self.fit_input() else {
            return;
        };
        if !matches!(fit(&input).verdict, Verdict::NeedsReencode { .. }) {
            return;
        }
        let kbps = self.settings.ac3_kbps;
        for t in &mut self.tracks {
            if t.track.keep && t.codec.is_some_and(|c| c.is_hd_audio()) {
                t.track.convert_kbps = Some(kbps);
            }
        }
    }

    fn fit_input(&self) -> Option<FitInput> {
        let duration_secs = match &self.mkv {
            Some(m) => m.is_measured().then_some(m.info.duration_secs)?,
            None => {
                self.measured.as_ref()?;
                self.title()?.playlist.duration_secs()
            }
        };
        Some(FitInput {
            target: self.target(),
            reserve_fraction: self.settings.reserve_percent / 100.0,
            duration_secs,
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

    // ---- Progetti ----

    fn project(&self) -> Option<Project> {
        let (disc, title) = match &self.mkv {
            Some(m) => (m.info.path.clone(), String::new()),
            None => (
                disc_folder(&self.disc.as_ref()?.root).to_path_buf(),
                self.title()?.name.clone(),
            ),
        };
        Some(Project {
            disc,
            title,
            default_audio: self.default_audio,
            start_subtitle: self.start_subtitle,
            force_reencode: self.mkv.as_ref().is_some_and(|m| m.force_reencode),
            tracks: self
                .tracks
                .iter()
                .map(|t| TrackChoice {
                    pid: t.track.pid,
                    keep: t.track.keep,
                    convert_kbps: t.track.convert_kbps,
                })
                .collect(),
            removed: self
                .full
                .as_ref()
                .map(|f| f.removed().clone())
                .or_else(|| self.pending_removed.clone())
                .unwrap_or_default(),
            settings: self.settings.clone(),
        })
    }

    fn save_project(&mut self) {
        let Some(p) = self.project() else { return };
        let name = format!("{}.bdking", self.source_name());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Progetto bdking", &["bdking"])
            .set_file_name(name)
            .save_file()
        {
            let json = serde_json::to_string_pretty(&p).unwrap_or_default();
            match std::fs::write(&path, json) {
                Ok(()) => self.notice = Some(format!("Progetto salvato in {}", path.display())),
                Err(e) => self.error = Some(format!("Salvataggio non riuscito: {e}")),
            }
        }
    }

    fn open_project(&mut self, path: &Path) {
        let p: Project = match std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(format!("Progetto non leggibile: {e}"));
                return;
            }
        };
        self.settings = p.settings;
        self.pending_choices = Some(p.tracks);
        self.pending_removed = Some(p.removed);
        self.open(p.disc);
        if let Some(m) = &mut self.mkv {
            m.force_reencode = p.force_reencode;
        }
        if let Some(i) = self
            .disc
            .as_ref()
            .and_then(|d| d.titles.iter().position(|t| t.name == p.title))
        {
            if i != self.selected_title {
                self.select_title(i);
            }
        }
        self.default_audio = p.default_audio;
        self.start_subtitle = p.start_subtitle;
    }

    // ---- Lavori e coda ----

    fn pick_output(&self) -> Option<PathBuf> {
        let name = self.source_name();
        match self.settings.output {
            Output::BdmvFolder => rfd::FileDialog::new()
                .set_title("Cartella di destinazione")
                .pick_folder()
                .map(|p| p.join(&name)),
            Output::Iso => rfd::FileDialog::new()
                .add_filter("Immagine ISO", &["iso"])
                .set_file_name(format!("{name}.iso"))
                .save_file(),
            Output::Mkv => rfd::FileDialog::new()
                .add_filter("Matroska", &["mkv"])
                .set_file_name(format!("{name}.mkv"))
                .save_file(),
        }
    }

    /// Prepara il lavoro del disco aperto e lo mette in coda.
    fn enqueue_current(&mut self, report: &FitReport) -> bool {
        if self.mkv.is_some() {
            return self.enqueue_mkv(report);
        }
        let Some(out_path) = self.pick_output() else {
            return false;
        };
        let spec = match self.job_spec(report, out_path) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                return false;
            }
        };
        match bdr_job::build_steps(&spec) {
            Ok(steps) => {
                let name = format!(
                    "{} ({})",
                    self.disc
                        .as_ref()
                        .map(|d| disc_name(&d.root))
                        .unwrap_or_default(),
                    self.title().map(|t| t.name.clone()).unwrap_or_default()
                );
                let detail = match &spec.reencode {
                    Some(r) => format!(
                        "Ricodifica con {} a {:.1} Mbit/s, {}",
                        r.encoder.name(),
                        r.video_kbps as f64 / 1000.0,
                        self.target().label()
                    ),
                    None => format!("Copia diretta, {}", self.target().label()),
                };
                self.queue.push(QueueItem {
                    name,
                    detail,
                    work: Work::Steps(steps),
                    work_dir: Some(spec.work_dir),
                    out_path: spec.out_path,
                    status: QueueStatus::Waiting,
                });
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    /// Mette in coda la copia del disco completo.
    fn enqueue_full_disc(&mut self) -> bool {
        let (Some(disc), Some(full)) = (&self.disc, &self.full) else {
            return false;
        };
        let Some(out_path) = self.pick_output() else {
            return false;
        };
        let name = disc_name(&disc.root);
        self.queue.push(QueueItem {
            name: format!("{name} (disco completo)"),
            detail: format!(
                "Copia con menu, {} clip alleggeriti, circa {}",
                full.edited_clips(),
                space_bar::gb(full.output_bytes())
            ),
            work: Work::FullDisc(Box::new(FullDiscSpec {
                bdmv: disc.root.clone(),
                removed: full.removed().clone(),
                output: self.settings.output,
                out_path: out_path.clone(),
                label: name,
            })),
            work_dir: None,
            out_path,
            status: QueueStatus::Waiting,
        });
        true
    }

    fn start_queue(&mut self) {
        self.run_queue = true;
        self.ran_any = false;
    }

    fn cancel_current(&mut self) {
        self.run_queue = false;
        if let Some(j) = &self.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn poll_queue(&mut self, ctx: &egui::Context) {
        if let (Some(i), Some(job)) = (self.running, self.job.clone()) {
            let s = job.snapshot();
            if s.outcome != Outcome::Running {
                let item = &mut self.queue[i];
                item.status = match s.outcome {
                    Outcome::Done => QueueStatus::Done,
                    Outcome::Cancelled => QueueStatus::Cancelled,
                    Outcome::Failed(e) => QueueStatus::Failed(e),
                    Outcome::Running => unreachable!(),
                };
                let lines = job.log_all();
                if self.settings.save_log {
                    let log_path = log_path_for(&item.out_path);
                    let _ = std::fs::write(&log_path, lines.join("\n"));
                }
                self.log.extend(lines);
                if item.status == QueueStatus::Done && self.settings.remove_work_files {
                    if let Some(d) = &item.work_dir {
                        let _ = std::fs::remove_dir_all(d);
                    }
                }
                if item.status != QueueStatus::Done {
                    self.run_queue = false;
                }
                self.running = None;
                self.ran_any = true;
            }
        }
        if self.running.is_none() && self.run_queue {
            if let Some(i) = self
                .queue
                .iter()
                .position(|q| q.status == QueueStatus::Waiting)
            {
                let item = &mut self.queue[i];
                if let Some(d) = &item.work_dir {
                    let _ = std::fs::create_dir_all(d);
                }
                item.status = QueueStatus::Running;
                self.log.push(format!("=== {} ===", item.name));
                self.job = Some(match &item.work {
                    Work::Steps(steps) => {
                        bdr_job::runner::spawn_with(steps.clone(), self.settings.priority)
                    }
                    Work::FullDisc(spec) => bdr_job::full_disc::spawn((**spec).clone()),
                });
                self.running = Some(i);
            } else {
                self.run_queue = false;
                if self.ran_any {
                    self.ran_any = false;
                    self.queue_finished(ctx);
                }
            }
        }
    }

    fn queue_finished(&mut self, ctx: &egui::Context) {
        let all_ok = self.queue.iter().all(|q| q.status == QueueStatus::Done);
        if self.settings.beep {
            system::beep();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Informational,
        ));
        if self.shutdown_after && all_ok {
            match system::shutdown() {
                Ok(()) => {
                    self.notice = Some(if cfg!(windows) {
                        "Il computer si spegne tra 2 minuti. Per annullare: shutdown /a".into()
                    } else {
                        "Spegnimento in corso.".into()
                    })
                }
                Err(e) => self.error = Some(format!("Spegnimento non riuscito: {e}")),
            }
        }
    }

    fn job_spec(&self, report: &FitReport, out_path: PathBuf) -> Result<JobSpec, String> {
        let no_title = || "Impossibile preparare il lavoro per questo titolo.".to_string();
        let disc = self.disc.as_ref().ok_or_else(no_title)?;
        let title = self.title().ok_or_else(no_title)?;
        let video = self
            .tracks
            .iter()
            .find(|t| t.track.kind == TrackKind::Video)
            .ok_or_else(no_title)?;
        let vcodec = match video.codec {
            Some(Codec::Hevc) => VideoCodec::Hevc,
            Some(Codec::Vc1) => VideoCodec::Vc1,
            Some(Codec::Mpeg2Video) | Some(Codec::Mpeg1Video) => VideoCodec::Mpeg2,
            _ => VideoCodec::Avc,
        };
        let pl_video = title.playlist.streams().and_then(|s| s.video.first());
        let uhd = pl_video.is_some_and(|v| v.is_uhd());
        let interlaced = pl_video.is_some_and(|v| matches!(v.video_format, Some(1 | 2 | 4)));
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
                clip_start_secs: g.clip_start_secs,
                clip_end_secs: g.clip_end_secs,
            })
            .collect();
        let video_pid = video.track.pid;
        let s = &self.settings;

        let reencode = match &report.verdict {
            Verdict::Fits { .. } => None,
            Verdict::NeedsReencode { video_kbps, .. } => {
                let encoder = match s.encoder {
                    EncoderChoice::X26x if uhd || vcodec == VideoCodec::Hevc => Encoder::X265,
                    EncoderChoice::X26x => Encoder::X264,
                    EncoderChoice::NvEnc => Encoder::NvEnc,
                    EncoderChoice::QsvEnc => Encoder::QsvEnc,
                    EncoderChoice::VceEnc => Encoder::VceEnc,
                };
                check_encoder(encoder)?;
                let hevc_out = matches!(encoder, Encoder::X265)
                    || (encoder.is_gpu() && (uhd || vcodec == VideoCodec::Hevc));
                let hdr = if hevc_out {
                    probe_hdr(&segments, video_pid)
                } else {
                    None
                };
                Some(Reencode {
                    encoder,
                    video_kbps: *video_kbps,
                    two_pass: s.two_pass,
                    preset: bdr_job::X26X_PRESETS[usize::from(s.quality.min(4))].to_string(),
                    hdr,
                    resize_720: s.resize_720,
                    // Solo per le sorgenti interlacciate (480i, 576i, 1080i).
                    deinterlace: s.deinterlace && interlaced,
                    quality: s.quality,
                    frame: None,
                })
            }
            Verdict::Impossible => return Err(
                "Non entra nemmeno ricodificando: togli delle tracce o scegli un disco più grande."
                    .into(),
            ),
        };
        let base = s
            .work_dir
            .clone()
            .unwrap_or_else(|| out_path.parent().unwrap_or(&out_path).to_path_buf());
        let work_dir = base.join(format!("bdking-temp-{}", disc_name(&disc.root)));

        Ok(JobSpec {
            mkv: None,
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
            extra_video_pids: self
                .kept(TrackKind::ExtraVideo)
                .map(|t| t.track.pid)
                .collect(),
            audio: self
                .kept_audio()
                .into_iter()
                .map(|t| AudioTrack {
                    pid: t.track.pid,
                    codec: audio_codec(t.codec),
                    language: t.track.language.clone(),
                    convert_to_ac3_kbps: t.track.convert_kbps,
                    channels: None,
                })
                .collect(),
            subtitles: self
                .kept(TrackKind::Subtitle)
                .map(|t| SubtitleTrack {
                    pid: t.track.pid,
                    language: t.track.language.clone(),
                    text: None,
                })
                .collect(),
            start_subtitle: self.start_subtitle(),
            reencode,
            output: s.output,
            work_dir,
            out_path,
        })
    }
}

/// Nome del disco dalla cartella, senza caratteri vietati nei nomi di file.
fn disc_name(root: &Path) -> String {
    let root = disc_folder(root);
    let n = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "film".into());
    safe_name(&n)
}

/// Toglie i caratteri vietati nei nomi di file.
fn safe_name(n: &str) -> String {
    n.chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect()
}

/// Cartella del disco: quella che contiene BDMV.
fn disc_folder(root: &Path) -> &Path {
    if root
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("BDMV"))
    {
        root.parent().unwrap_or(root)
    } else {
        root
    }
}

/// Errore se il codificatore scelto usa una scheda video ma non è installato.
fn check_encoder(encoder: Encoder) -> Result<(), String> {
    if encoder.is_gpu() && bdr_tools::find(encoder.tool()).is_none() {
        return Err(format!(
            "{} non è installato su questo computer: scegli un altro codificatore in Impostazioni.",
            encoder.tool().binary()
        ));
    }
    Ok(())
}

/// Il registro si salva accanto al risultato.
fn log_path_for(out: &Path) -> PathBuf {
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bdking".into());
    out.parent()
        .unwrap_or(out)
        .join(format!("{stem}-registro-bdking.txt"))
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
        must_convert: false,
        better_converted: false,
        forced: false,
        ac3_kbps: None,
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
    let mut cmd = std::process::Command::new(ffprobe);
    cmd.args(bdr_job::hdr::ffprobe_args(&input, pid));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    bdr_job::hdr::parse_ffprobe(&String::from_utf8_lossy(&out.stdout))
}

fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_analysis();
        self.poll_mkv();
        self.poll_queue(ctx);
        let loading = self.full.as_mut().is_some_and(FullDisc::poll);
        let loading = loading || self.mkv.as_ref().is_some_and(MkvFile::is_scanning);
        if loading || self.analysis.is_some() || self.running.is_some() || self.run_queue {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if self.settings != self.saved_settings {
            let _ = self.settings.save();
            self.saved_settings = self.settings.clone();
        }
        let report = self.fit_input().map(|i| fit(&i));
        self.menu_bar(ctx);
        self.bottom_panel(ctx, report.as_ref());
        self.side_panel(ctx);
        self.central_panel(ctx, report.as_ref());
        self.windows(ctx);
    }
}
