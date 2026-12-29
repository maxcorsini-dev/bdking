//! Esecuzione dei passi di un lavoro in un thread separato, con avanzamento,
//! registro e annullamento condivisi con l'interfaccia.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use crate::{ProgressKind, Step};

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Debug)]
pub struct JobState {
    pub cancel: AtomicBool,
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    step_index: usize,
    step_label: String,
    /// Avanzamento del passo corrente, da 0 a 1.
    step_fraction: f64,
    weights: Vec<f64>,
    /// Ultima riga di avanzamento del programma (fotogrammi, velocità, tempo restante).
    detail: String,
    /// Ultima soglia del 5% scritta nel registro.
    logged_step: u32,
    fps: Option<f64>,
    /// Ultimo numero di fotogrammi fatti indicato dall'encoder.
    frames: Option<u64>,
    step_started: Instant,
    job_started: Instant,
    log: Vec<String>,
    outcome: Outcome,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub step_index: usize,
    pub step_count: usize,
    pub step_label: String,
    pub step_fraction: f64,
    /// Avanzamento complessivo pesato, da 0 a 1.
    pub overall: f64,
    pub outcome: Outcome,
    pub detail: String,
    /// Fotogrammi al secondo del passo corrente, se il programma li indica.
    pub fps: Option<f64>,
    pub step_elapsed_secs: f64,
    pub job_elapsed_secs: f64,
    /// Stima del tempo che manca al passo corrente.
    pub step_remaining_secs: Option<f64>,
    /// Stima del tempo che manca a tutto il lavoro.
    pub job_remaining_secs: Option<f64>,
}

impl JobState {
    fn new(weights: Vec<f64>) -> Self {
        Self {
            cancel: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                step_index: 0,
                step_label: String::new(),
                step_fraction: 0.0,
                weights,
                detail: String::new(),
                logged_step: 0,
                fps: None,
                frames: None,
                step_started: Instant::now(),
                job_started: Instant::now(),
                log: Vec::new(),
                outcome: Outcome::Running,
            }),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let i = self.inner.lock().unwrap();
        let total: f64 = i.weights.iter().sum::<f64>().max(f64::EPSILON);
        let done: f64 = i.weights.iter().take(i.step_index).sum();
        let current = i.weights.get(i.step_index).copied().unwrap_or(0.0) * i.step_fraction;
        let overall = if i.outcome == Outcome::Done {
            1.0
        } else {
            ((done + current) / total).min(1.0)
        };
        Snapshot {
            step_index: i.step_index,
            step_count: i.weights.len(),
            step_label: i.step_label.clone(),
            step_fraction: i.step_fraction,
            overall,
            outcome: i.outcome.clone(),
            detail: i.detail.clone(),
            fps: i.fps,
            step_elapsed_secs: i.step_started.elapsed().as_secs_f64(),
            job_elapsed_secs: i.job_started.elapsed().as_secs_f64(),
            step_remaining_secs: remaining_secs(
                i.step_fraction,
                i.step_started.elapsed().as_secs_f64(),
            ),
            job_remaining_secs: remaining_secs(overall, i.job_started.elapsed().as_secs_f64()),
        }
    }

    /// Tutto il registro, per salvarlo su file.
    pub fn log_all(&self) -> Vec<String> {
        self.inner.lock().unwrap().log.clone()
    }

    /// Ultime righe del registro.
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let i = self.inner.lock().unwrap();
        i.log.iter().rev().take(n).rev().cloned().collect()
    }

    pub(crate) fn log(&self, line: impl Into<String>) {
        let mut i = self.inner.lock().unwrap();
        i.log.push(line.into());
        let len = i.log.len();
        if len > 5000 {
            i.log.drain(0..len - 5000);
        }
    }

    pub(crate) fn set_fraction(&self, f: f64) {
        self.inner.lock().unwrap().step_fraction = f.clamp(0.0, 1.0);
    }
}

/// Avvia in un thread un lavoro svolto da bdking stesso, senza programmi esterni.
pub(crate) fn spawn_native(
    label: &str,
    work: impl FnOnce(&JobState) -> Outcome + Send + 'static,
) -> Arc<JobState> {
    let state = Arc::new(JobState::new(vec![1.0]));
    state.inner.lock().unwrap().step_label = label.to_string();
    let st = Arc::clone(&state);
    thread::spawn(move || {
        let outcome = work(&st);
        finish(&st, outcome);
    });
    state
}

fn finish(st: &JobState, outcome: Outcome) {
    st.log(match &outcome {
        Outcome::Done => "Lavoro completato.".to_string(),
        Outcome::Cancelled => "Lavoro annullato.".to_string(),
        Outcome::Failed(e) => format!("Errore: {e}"),
        Outcome::Running => String::new(),
    });
    st.inner.lock().unwrap().outcome = outcome;
}

/// Velocità in fotogrammi al secondo da una riga di FFmpeg (`fps=23.9`) o
/// degli encoder di rigaya (`... frames: 95.2 fps, ...`).
pub fn parse_fps(line: &str) -> Option<f64> {
    let line = line.trim();
    if let Some(v) = line.strip_prefix("fps=") {
        return v.trim().parse().ok().filter(|f: &f64| *f > 0.0);
    }
    let (before, _) = line.split_once(" fps")?;
    before
        .rsplit([' ', ':'])
        .next()?
        .parse()
        .ok()
        .filter(|f: &f64| *f > 0.0)
}

/// Fotogrammi fatti da una riga degli encoder di rigaya:
/// `[42.1%] 1234 frames: ...`, `1234 frames: ...` o `encoded 1234 frames, ...`.
pub fn parse_frames(line: &str) -> Option<u64> {
    let mut line = line.trim_start();
    if let Some(rest) = line.strip_prefix('[') {
        line = rest.split_once(']')?.1;
    }
    let line = line.trim_start();
    let line = line.strip_prefix("encoded ").unwrap_or(line);
    let (count, _) = line.split_once(" frames")?;
    count.trim().parse().ok()
}

/// Tempo che manca, stimato da quanto è passato e da quanto è fatto.
pub fn remaining_secs(fraction: f64, elapsed_secs: f64) -> Option<f64> {
    (fraction > 0.001 && fraction < 1.0).then_some(elapsed_secs * (1.0 - fraction) / fraction)
}

/// Confronta i fotogrammi codificati con quelli attesi dalla playlist.
/// Uno scarto oltre l'1% vuol dire che il film potrebbe essere incompleto.
pub fn check_frames(step: &Step, done: Option<u64>) -> Option<String> {
    let ProgressKind::Frames { total_frames } = step.progress else {
        return None;
    };
    let done = done?;
    let diff = done.abs_diff(total_frames) as f64 / total_frames.max(1) as f64;
    Some(if diff > 0.01 {
        format!(
            "ATTENZIONE: codificati {done} fotogrammi, la playlist ne prevede {total_frames} \
             ({:+.1}%). Controlla che il film sia completo.",
            (done as f64 - total_frames as f64) * 100.0 / total_frames.max(1) as f64
        )
    } else {
        format!(
            "Controllo durata: {done} fotogrammi su {total_frames} previsti dalla playlist, ok."
        )
    })
}

fn log_frame_check(step: &Step, st: &JobState) {
    // Il lock va lasciato prima di scrivere nel registro, che lo richiede: in un
    // `if let` resterebbe preso, bloccando il lavoro e la finestra.
    let done = st.inner.lock().unwrap().frames;
    if let Some(msg) = check_frames(step, done) {
        st.log(msg);
    }
}

/// Interpreta una riga di uscita e restituisce l'avanzamento del passo, se presente.
pub fn parse_progress(kind: &ProgressKind, line: &str) -> Option<f64> {
    match kind {
        ProgressKind::Ffmpeg { duration_secs } if *duration_secs > 0.0 => {
            let us: f64 = line.strip_prefix("out_time_us=")?.trim().parse().ok()?;
            Some(us / 1e6 / duration_secs)
        }
        ProgressKind::Frames { total_frames } => {
            // La percentuale stampata dall'encoder si basa sulla sua stima della
            // durata, che con l'elenco ffconcat può essere sbagliata: conta i
            // fotogrammi rispetto a quelli della playlist.
            let frames = parse_frames(line)? as f64;
            Some((frames / (*total_frames).max(1) as f64).min(1.0))
        }
        ProgressKind::TsMuxer => {
            let pct = line.trim().strip_suffix("% complete")?;
            Some(pct.trim().parse::<f64>().ok()? / 100.0)
        }
        _ => None,
    }
}

/// Priorità dei programmi avviati.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Priority {
    /// Bassa: il computer resta usabile durante la ricodifica.
    #[default]
    Idle,
    Normal,
    High,
}

/// Avvia i passi in un thread con priorità bassa.
pub fn spawn(steps: Vec<Step>) -> Arc<JobState> {
    spawn_with(steps, Priority::Idle)
}

/// Avvia i passi in un thread. Ogni passo trova il proprio programma con `bdr_tools`.
pub fn spawn_with(steps: Vec<Step>, priority: Priority) -> Arc<JobState> {
    let state = Arc::new(JobState::new(steps.iter().map(|s| s.weight).collect()));
    let st = Arc::clone(&state);
    thread::spawn(move || {
        let outcome = run_all(&steps, &st, priority);
        finish(&st, outcome);
    });
    state
}

fn run_all(steps: &[Step], st: &Arc<JobState>, priority: Priority) -> Outcome {
    for (idx, step) in steps.iter().enumerate() {
        if st.cancel.load(Ordering::Relaxed) {
            return Outcome::Cancelled;
        }
        {
            let mut i = st.inner.lock().unwrap();
            i.step_index = idx;
            i.step_label = step.label.clone();
            i.step_fraction = 0.0;
            i.detail.clear();
            i.logged_step = 0;
            i.fps = None;
            i.frames = None;
            i.step_started = Instant::now();
        }
        for (path, content) in &step.write_files {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(path, content) {
                return Outcome::Failed(format!("impossibile scrivere {}: {e}", path.display()));
            }
        }
        let Some(program) = bdr_tools::find(step.tool) else {
            return Outcome::Failed(format!(
                "{} non trovato: reinstallare bdking",
                step.tool.binary()
            ));
        };
        st.log(format!("> {} {}", program.display(), step.args.join(" ")));
        let mut cmd = Command::new(&program);
        cmd.args(&step.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let class: u32 = match priority {
                Priority::Idle => 0x0000_0040,
                Priority::Normal => 0x0000_0020,
                Priority::High => 0x0000_0080,
            };
            cmd.creation_flags(CREATE_NO_WINDOW | class);
        }
        let child = cmd.spawn();
        #[cfg(unix)]
        if let Ok(c) = &child {
            // Su Linux e macOS la priorità si cambia con `renice` dopo l'avvio.
            let nice = match priority {
                Priority::Idle => Some("19"),
                Priority::Normal => None,
                Priority::High => Some("-5"),
            };
            if let Some(n) = nice {
                let _ = Command::new("renice")
                    .args(["-n", n, "-p", &c.id().to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                return Outcome::Failed(format!("avvio di {} fallito: {e}", program.display()))
            }
        };
        match wait_with_progress(&mut child, step, st) {
            Ok(true) => {
                for j in &step.joins {
                    st.log("Aggiungo al TrueHD la parte Dolby Digital richiesta dai Blu-ray.");
                    match j.apply(|| st.cancel.load(Ordering::Relaxed)) {
                        Ok(()) => {}
                        Err(_) if st.cancel.load(Ordering::Relaxed) => return Outcome::Cancelled,
                        Err(e) => return Outcome::Failed(format!("traccia TrueHD: {e}")),
                    }
                }
                if let Some(fix) = &step.startup {
                    // Il disco funziona anche senza: si vedrebbero solo i sottotitoli.
                    st.log(match fix.apply() {
                        Ok(n) if n > 0 => "Impostati audio e sottotitoli di avvio.".into(),
                        Ok(_) => "ATTENZIONE: comando di avvio non trovato, i sottotitoli \
                                  potrebbero accendersi da soli."
                            .to_string(),
                        Err(e) => format!("ATTENZIONE: avvio del disco non corretto: {e}"),
                    });
                }
                st.set_fraction(1.0);
                log_frame_check(step, st);
            }
            Ok(false) => return Outcome::Cancelled,
            Err(e) => return Outcome::Failed(e),
        }
    }
    Outcome::Done
}

/// Legge stdout e stderr riga per riga (anche separate da `\r`) finché il processo termina.
fn wait_with_progress(child: &mut Child, step: &Step, st: &Arc<JobState>) -> Result<bool, String> {
    let readers: Vec<Box<dyn Read + Send>> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .collect();
    let handles: Vec<_> = readers
        .into_iter()
        .map(|mut r| {
            let st = Arc::clone(st);
            let kind = step.progress.clone();
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let mut line = Vec::new();
                while let Ok(n) = r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    for &b in &buf[..n] {
                        if b == b'\n' || b == b'\r' {
                            handle_line(&st, &kind, &line);
                            line.clear();
                        } else {
                            line.push(b);
                        }
                    }
                }
                handle_line(&st, &kind, &line);
            })
        })
        .collect();

    loop {
        if st.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                for h in handles {
                    let _ = h.join();
                }
                return if status.success() {
                    Ok(true)
                } else {
                    Err(format!(
                        "{} terminato con codice {:?}",
                        step.tool.binary(),
                        status.code()
                    ))
                };
            }
            Ok(None) => thread::sleep(std::time::Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn handle_line(st: &JobState, kind: &ProgressKind, line: &[u8]) {
    if line.is_empty() {
        return;
    }
    let text = String::from_utf8_lossy(line);
    if let Some(fps) = parse_fps(&text) {
        st.inner.lock().unwrap().fps = Some(fps);
    }
    if matches!(kind, ProgressKind::Frames { .. }) {
        if let Some(n) = parse_frames(&text) {
            st.inner.lock().unwrap().frames = Some(n);
        }
    }
    if let Some(f) = parse_progress(kind, &text) {
        st.set_fraction(f);
        if matches!(kind, ProgressKind::Frames { .. }) {
            // Nel registro una riga ogni 5%, così si vede che il lavoro avanza.
            let mut i = st.inner.lock().unwrap();
            i.detail = text.trim().to_string();
            let step = (f * 20.0).floor() as u32;
            if step > i.logged_step {
                i.logged_step = step;
                drop(i);
                st.log(text.trim().to_string());
            }
        }
        return;
    }
    // Le altre righe di -progress (frame=, fps=...) non servono nel registro.
    if matches!(kind, ProgressKind::Ffmpeg { .. }) && text.contains('=') && !text.contains(' ') {
        return;
    }
    st.log(text.into_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffmpeg_and_tsmuxer_progress() {
        let ff = ProgressKind::Ffmpeg {
            duration_secs: 100.0,
        };
        assert_eq!(parse_progress(&ff, "out_time_us=25000000"), Some(0.25));
        assert_eq!(parse_progress(&ff, "frame=100"), None);
        assert_eq!(
            parse_progress(&ProgressKind::TsMuxer, "42.5% complete"),
            Some(0.425)
        );
        assert_eq!(
            parse_progress(&ProgressKind::TsMuxer, "Processing..."),
            None
        );
    }

    #[test]
    fn parses_rigaya_progress() {
        let k = ProgressKind::Frames { total_frames: 2000 };
        let line = "[25.0%] 3000 frames: 95.2 fps, 41000 kb/s, remain 0:10:00";
        // La percentuale dell'encoder si ignora: contano i fotogrammi.
        assert_eq!(parse_progress(&k, line), Some(1.0));
        assert_eq!(
            parse_progress(&k, "[90.0%] 500 frames: 95.2 fps, 41000 kb/s"),
            Some(0.25)
        );
        assert_eq!(
            parse_progress(&k, "500 frames: 95.2 fps, 41000 kb/s"),
            Some(0.25)
        );
        assert_eq!(
            parse_frames("encoded 147934 frames, 38.12 fps, 58926.19 kbps"),
            Some(147934)
        );
        assert_eq!(parse_progress(&k, "NVEncC (x64) 8.0"), None);
        assert_eq!(parse_fps(line), Some(95.2));
        assert_eq!(parse_fps("fps=23.98"), Some(23.98));
        assert_eq!(parse_fps("frame=100"), None);
    }

    fn gpu_step() -> Step {
        Step {
            label: String::new(),
            tool: bdr_tools::Tool::NvEncC,
            args: vec![],
            progress: ProgressKind::Frames {
                total_frames: 147_950,
            },
            weight: 1.0,
            write_files: vec![],
            startup: None,
            joins: vec![],
        }
    }

    #[test]
    fn frame_check_does_not_lock_the_job() {
        let st = Arc::new(JobState::new(vec![1.0]));
        st.inner.lock().unwrap().frames = Some(147_934);
        let (tx, rx) = std::sync::mpsc::channel();
        let job = Arc::clone(&st);
        thread::spawn(move || {
            log_frame_check(&gpu_step(), &job);
            tx.send(()).unwrap();
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(done.is_ok(), "il lavoro si è bloccato");
        assert!(st.log_all()[0].contains("147934 fotogrammi"));
    }

    #[test]
    fn warns_when_frames_do_not_match_playlist() {
        let step = gpu_step();
        assert!(check_frames(&step, Some(147_934)).unwrap().contains("ok"));
        assert!(check_frames(&step, Some(141_000))
            .unwrap()
            .starts_with("ATTENZIONE"));
    }

    #[test]
    fn remaining_time_from_elapsed() {
        assert_eq!(remaining_secs(0.25, 600.0), Some(1800.0));
        assert_eq!(remaining_secs(0.0, 600.0), None);
    }

    #[test]
    fn overall_progress_is_weighted() {
        let st = JobState::new(vec![1.0, 3.0]);
        st.set_fraction(0.5);
        assert!((st.snapshot().overall - 0.125).abs() < 1e-9);
        st.inner.lock().unwrap().step_index = 1;
        st.set_fraction(0.0);
        assert!((st.snapshot().overall - 0.25).abs() < 1e-9);
    }
}
