//! Copia del disco completo, menu compresi, senza le tracce scelte.
//!
//! Non usa programmi esterni: ogni file viene copiato com'è, tranne i clip da cui
//! si tolgono tracce, i loro CLPI e le playlist che li usano (anche in `BACKUP`).
//! Il video non viene toccato, quindi la qualità è quella dell'originale.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use bdr_formats::edit::{rewrite_mpls, stem_if, ClipEdit, DiscEditor, Removed};
use bdr_formats::filter::{check_clear, filter_m2ts};
use bdr_udf::IsoWriter;

use crate::runner::{spawn_native, JobState, Outcome};
use crate::Output;

/// Cartelle del disco che si copiano. Le altre (per esempio quelle lasciate dai
/// programmi di estrazione) non fanno parte di un Blu-ray in chiaro.
const TOP_DIRS: [&str; 2] = ["BDMV", "CERTIFICATE"];
const BUFFER: usize = 4 * 1024 * 1024;
const UNIT: usize = 6144;

#[derive(Debug, Clone)]
pub struct FullDiscSpec {
    /// Cartella `BDMV` del disco sorgente.
    pub bdmv: PathBuf,
    pub removed: Removed,
    /// [`Output::Iso`] oppure [`Output::BdmvFolder`].
    pub output: Output,
    pub out_path: PathBuf,
    /// Nome del volume nell'immagine ISO.
    pub label: String,
}

/// File del disco: percorso nell'uscita (con `/`), sorgente e dimensione.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    pub source: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Contents {
    pub dirs: Vec<String>,
    pub files: Vec<SourceFile>,
}

impl Contents {
    /// Elenca `BDMV` e `CERTIFICATE`.
    pub fn read(bdmv: &Path) -> std::io::Result<Self> {
        let mut c = Self::default();
        c.walk(bdmv, TOP_DIRS[0])?;
        if let Some(parent) = bdmv.parent() {
            let cert = parent.join(TOP_DIRS[1]);
            if cert.is_dir() {
                c.walk(&cert, TOP_DIRS[1])?;
            }
        }
        // I file piccoli prima dei flussi: il lettore li trova vicini.
        c.files.sort_by(|a, b| {
            let stream = |f: &SourceFile| f.path.starts_with("BDMV/STREAM/");
            (stream(a), &a.path).cmp(&(stream(b), &b.path))
        });
        Ok(c)
    }

    fn walk(&mut self, dir: &Path, path: &str) -> std::io::Result<()> {
        self.dirs.push(path.to_string());
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let meta = std::fs::metadata(e.path())?;
            let sub = format!("{path}/{}", e.file_name().to_string_lossy());
            if meta.is_dir() {
                self.walk(&e.path(), &sub)?;
            } else {
                self.files.push(SourceFile {
                    path: sub,
                    source: e.path(),
                    size: meta.len(),
                });
            }
        }
        Ok(())
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// Dove finiscono i file.
enum Sink {
    Folder {
        root: PathBuf,
        file: Option<BufWriter<File>>,
    },
    Iso(Box<IsoWriter<BufWriter<File>>>),
}

impl Sink {
    fn start(&mut self, path: &str) -> Result<(), String> {
        match self {
            Sink::Folder { root, file } => {
                if let Some(mut f) = file.take() {
                    f.flush().map_err(|e| e.to_string())?;
                }
                let p = root.join(path);
                let f = File::create(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                *file = Some(BufWriter::with_capacity(BUFFER, f));
                Ok(())
            }
            Sink::Iso(w) => w.start_file(path).map_err(|e| e.to_string()),
        }
    }

    fn finish(self) -> Result<Option<u64>, String> {
        match self {
            Sink::Folder { file, .. } => {
                if let Some(mut f) = file {
                    f.flush().map_err(|e| e.to_string())?;
                }
                Ok(None)
            }
            Sink::Iso(w) => w.finish().map(Some).map_err(|e| e.to_string()),
        }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Sink::Folder { file: Some(f), .. } => f.write(buf),
            Sink::Folder { file: None, .. } => Err(std::io::Error::other("nessun file aperto")),
            Sink::Iso(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum Stop {
    Cancelled,
    Failed(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Stop::Failed(e)
    }
}

/// Avvia la copia in un thread.
pub fn spawn(spec: FullDiscSpec) -> Arc<JobState> {
    spawn_native("Copia del disco completo", move |st| match run(&spec, st) {
        Ok(()) => Outcome::Done,
        Err(Stop::Cancelled) => Outcome::Cancelled,
        Err(Stop::Failed(e)) => Outcome::Failed(e),
    })
}

/// File provvisorio dell'immagine: prende il nome definitivo solo a lavoro finito,
/// così un'interruzione non rovina un'immagine precedente.
fn partial_path(out: &Path) -> PathBuf {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(".parziale");
    out.with_file_name(name)
}

fn run(spec: &FullDiscSpec, st: &JobState) -> Result<(), Stop> {
    st.log(format!(
        "> Copia completa di {} in {}",
        spec.bdmv.display(),
        spec.out_path.display()
    ));
    let contents = Contents::read(&spec.bdmv)
        .map_err(|e| format!("lettura di {}: {e}", spec.bdmv.display()))?;
    let editor = DiscEditor::load(&spec.bdmv).map_err(|e| e.to_string())?;
    let edits = editor.edits(&spec.removed);
    for f in &editor.unreadable {
        st.log(format!("Attenzione: {f} non è leggibile, copiato com'è."));
    }
    if editor.is_3d && spec.output == Output::Iso {
        return Err(Stop::Failed(
            "i dischi 3D si possono copiare solo come cartella BDMV".into(),
        ));
    }
    st.log(format!(
        "{} file, {:.2} GB; clip da alleggerire: {}",
        contents.files.len(),
        contents.total_bytes() as f64 / 1e9,
        edits.len()
    ));

    match spec.output {
        Output::BdmvFolder => {
            let root = &spec.out_path;
            for d in TOP_DIRS {
                if root.join(d).exists() {
                    return Err(Stop::Failed(format!(
                        "{} contiene già una cartella {d}: scegli un'altra destinazione",
                        root.display()
                    )));
                }
            }
            let made = |e: std::io::Error| format!("{}: {e}", root.display());
            for d in &contents.dirs {
                std::fs::create_dir_all(root.join(d)).map_err(made)?;
            }
            let sink = Sink::Folder {
                root: root.clone(),
                file: None,
            };
            let r = copy_all(&contents, &editor, &edits, sink, st);
            if r.is_err() {
                // Cartelle create qui sopra: prima non esistevano.
                for d in TOP_DIRS {
                    let _ = std::fs::remove_dir_all(root.join(d));
                }
            }
            r
        }
        Output::Iso => {
            let tmp = partial_path(&spec.out_path);
            let file = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
            let r = IsoWriter::new(
                BufWriter::with_capacity(BUFFER, file),
                &spec.label,
                contents.dirs.iter().cloned(),
                contents.files.iter().map(|f| f.path.clone()),
            )
            .map_err(|e| Stop::Failed(e.to_string()))
            .and_then(|w| copy_all(&contents, &editor, &edits, Sink::Iso(Box::new(w)), st))
            .and_then(|()| {
                std::fs::rename(&tmp, &spec.out_path)
                    .map_err(|e| Stop::Failed(format!("{}: {e}", spec.out_path.display())))
            });
            if r.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            r
        }
        Output::Mkv => Err(Stop::Failed(
            "il disco completo si può creare solo come ISO o cartella BDMV".into(),
        )),
    }
}

/// Se `path` è un file `ext` in `dir` (anche nella copia di `BACKUP`), il suo nome
/// senza estensione.
fn stem_in(path: &str, dir: &str, ext: &str) -> Option<String> {
    let (parent, name) = path.rsplit_once('/')?;
    let ok = parent == format!("BDMV/{dir}") || parent == format!("BDMV/BACKUP/{dir}");
    ok.then(|| stem_if(name, ext)).flatten()
}

fn copy_all(
    contents: &Contents,
    editor: &DiscEditor,
    edits: &BTreeMap<String, ClipEdit>,
    mut sink: Sink,
    st: &JobState,
) -> Result<(), Stop> {
    let total = contents.total_bytes().max(1) as f64;
    let mut done = 0u64;
    let mut progress = |n: u64| {
        done += n;
        st.set_fraction(done as f64 / total);
        !st.cancel.load(Ordering::Relaxed)
    };
    // I CLPI dei clip modificati si scrivono dopo i clip.
    let mut late: BTreeMap<String, Vec<&SourceFile>> = BTreeMap::new();

    for f in &contents.files {
        let named = |e: &dyn std::fmt::Display| Stop::Failed(format!("{}: {e}", f.path));
        if let Some(clip) = stem_in(&f.path, "CLIPINF", "clpi").filter(|c| edits.contains_key(c)) {
            late.entry(clip).or_default().push(f);
            continue;
        }
        sink.start(&f.path)?;
        if stem_in(&f.path, "PLAYLIST", "mpls").is_some() {
            let data = std::fs::read(&f.source).map_err(|e| named(&e))?;
            // Una playlist illeggibile si copia com'è, come segnalato sopra.
            let data = match rewrite_mpls(&data, edits) {
                Ok(new) => new,
                Err(_) if edits.is_empty() || editor_skips(editor, &f.path) => data,
                Err(e) => return Err(named(&e)),
            };
            sink.write_all(&data).map_err(|e| named(&e))?;
            if !progress(f.size) {
                return Err(Stop::Cancelled);
            }
            continue;
        }

        let mut input = File::open(&f.source).map_err(|e| named(&e))?;
        let clip = stem_in(&f.path, "STREAM", "m2ts");
        let edit = clip.as_ref().and_then(|c| Some((c, edits.get(c)?)));
        if let Some((clip, edit)) = edit {
            let info = editor
                .clips
                .get(clip)
                .ok_or_else(|| named(&"manca il file CLPI"))?;
            let spec = info.filter_spec(edit).map_err(|e| named(&e))?;
            let res = filter_m2ts(&mut input, &mut sink, &spec, &mut progress).map_err(|e| {
                if matches!(e, bdr_formats::Error::Cancelled) {
                    Stop::Cancelled
                } else {
                    named(&e)
                }
            })?;
            let (clpi, misplaced) = info.rewrite(edit, &spec, &res).map_err(|e| named(&e))?;
            st.log(format!(
                "{}: da {:.2} a {:.2} GB",
                f.path,
                f64::from(res.packets_in) * 192.0 / 1e9,
                f64::from(res.packets_out) * 192.0 / 1e9
            ));
            if misplaced > 0 {
                st.log(format!(
                    "Attenzione: {misplaced} punti dell'indice di {clip} non cadono sul video."
                ));
            }
            for c in late.remove(clip).unwrap_or_default() {
                sink.start(&c.path)?;
                sink.write_all(&clpi)
                    .map_err(|e| Stop::Failed(format!("{}: {e}", c.path)))?;
                if !progress(c.size) {
                    return Err(Stop::Cancelled);
                }
            }
        } else {
            let mut buf = vec![0u8; BUFFER];
            let mut first = clip.is_some();
            loop {
                let n = input.read(&mut buf).map_err(|e| named(&e))?;
                if n == 0 {
                    break;
                }
                if std::mem::take(&mut first) {
                    check_clear(&buf[..n.min(UNIT)]).map_err(|e| named(&e))?;
                }
                sink.write_all(&buf[..n]).map_err(|e| named(&e))?;
                if !progress(n as u64) {
                    return Err(Stop::Cancelled);
                }
            }
        }
    }
    if let Some(clip) = late.keys().next() {
        return Err(Stop::Failed(format!("manca il flusso {clip}.m2ts")));
    }
    if let Some(size) = sink.finish()? {
        st.log(format!("Immagine ISO: {:.2} GB", size as f64 / 1e9));
    }
    st.set_fraction(1.0);
    Ok(())
}

fn editor_skips(editor: &DiscEditor, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    editor.unreadable.iter().any(|u| u == name)
}
