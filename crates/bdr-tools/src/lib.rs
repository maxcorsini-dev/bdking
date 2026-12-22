//! Ricerca degli strumenti esterni (ffmpeg, mkvmerge, tsMuxeR, NVEncC...).
//!
//! L'installer copia gli strumenti nella cartella `tools/` accanto all'eseguibile.
//! L'ordine di ricerca è: variabile `BDKING_TOOLS_DIR`, cartella `tools/`
//! accanto all'eseguibile, `../Resources/tools` (bundle macOS), poi il `PATH`.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Strumenti che bdking sa usare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Tool {
    Ffmpeg,
    Ffprobe,
    Mkvmerge,
    TsMuxer,
    NvEncC,
    QsvEncC,
    VceEncC,
}

impl Tool {
    pub const ALL: [Tool; 7] = [
        Tool::Ffmpeg,
        Tool::Ffprobe,
        Tool::Mkvmerge,
        Tool::TsMuxer,
        Tool::NvEncC,
        Tool::QsvEncC,
        Tool::VceEncC,
    ];

    /// Nome dell'eseguibile senza estensione.
    pub fn binary(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::Mkvmerge => "mkvmerge",
            Tool::TsMuxer => "tsMuxeR",
            Tool::NvEncC => "NVEncC",
            Tool::QsvEncC => "QSVEncC",
            Tool::VceEncC => "VCEEncC",
        }
    }

    /// Senza questi strumenti bdking non può funzionare. MKVToolNix per ora non
    /// serve a nessun passo (i file MKV li scrive FFmpeg) ed è facoltativo.
    pub fn required(self) -> bool {
        matches!(self, Tool::Ffmpeg | Tool::Ffprobe | Tool::TsMuxer)
    }

    /// Encoder GPU: disponibili solo su alcuni sistemi.
    pub fn is_gpu_encoder(self) -> bool {
        matches!(self, Tool::NvEncC | Tool::QsvEncC | Tool::VceEncC)
    }

    /// Nomi di file accettati: le build x64 di rigaya si chiamano ad esempio `NVEncC64`.
    fn file_names(self) -> Vec<String> {
        let mut names = vec![self.binary().to_string()];
        if self.is_gpu_encoder() {
            names.push(format!("{}64", self.binary()));
        }
        names
            .into_iter()
            .map(|n| format!("{n}{}", std::env::consts::EXE_SUFFIX))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub tool: Tool,
    pub path: Option<PathBuf>,
}

/// Cartelle in cui cercare, in ordine di priorità.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("BDKING_TOOLS_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir.join("tools"));
        dirs.push(exe_dir.join("../Resources/tools"));
        dirs.push(exe_dir.join("../lib/bdking/tools"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs
}

/// Cerca lo strumento in ogni cartella e nelle sue sottocartelle dirette
/// (l'installer mette ogni strumento in `tools/<nome>/` con le sue librerie).
pub fn find_in(tool: Tool, dirs: &[PathBuf]) -> Option<PathBuf> {
    let names = tool.file_names();
    dirs.iter()
        .flat_map(|d| {
            let mut candidates = vec![d.clone()];
            if let Ok(rd) = std::fs::read_dir(d) {
                candidates.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
            }
            candidates
        })
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

pub fn find(tool: Tool) -> Option<PathBuf> {
    find_in(tool, &search_dirs())
}

/// Stato di tutti gli strumenti, da mostrare nella schermata iniziale.
pub fn inventory() -> Vec<Found> {
    let dirs = search_dirs();
    Tool::ALL
        .iter()
        .map(|&tool| Found {
            tool,
            path: find_in(tool, &dirs),
        })
        .collect()
}

/// Strumenti obbligatori mancanti: se la lista non è vuota l'installazione è incompleta.
pub fn missing_required(inv: &[Found]) -> Vec<Tool> {
    inv.iter()
        .filter(|f| f.tool.required() && f.path.is_none())
        .map(|f| f.tool)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tool_in_given_dir_and_reports_missing() {
        let dir = std::env::temp_dir().join(format!("bdking-tools-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::consts::EXE_SUFFIX;
        std::fs::write(dir.join(format!("ffmpeg{exe}")), b"").unwrap();
        std::fs::create_dir_all(dir.join("nvencc")).unwrap();
        std::fs::write(dir.join("nvencc").join(format!("NVEncC64{exe}")), b"").unwrap();
        let dirs = vec![dir.clone()];
        assert_eq!(
            find_in(Tool::Ffmpeg, &dirs),
            Some(dir.join(format!("ffmpeg{exe}")))
        );
        assert_eq!(
            find_in(Tool::NvEncC, &dirs),
            Some(dir.join("nvencc").join(format!("NVEncC64{exe}")))
        );
        assert_eq!(find_in(Tool::Mkvmerge, &dirs), None);

        let inv: Vec<Found> = Tool::ALL
            .iter()
            .map(|&tool| Found {
                tool,
                path: find_in(tool, &dirs),
            })
            .collect();
        let missing = missing_required(&inv);
        assert!(!missing.contains(&Tool::Ffmpeg));
        assert!(missing.contains(&Tool::TsMuxer));
        assert!(!missing.contains(&Tool::Mkvmerge));
        assert!(
            !missing.contains(&Tool::NvEncC),
            "gli encoder GPU sono facoltativi"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
