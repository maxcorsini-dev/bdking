//! Analisi di una cartella Blu-ray in chiaro.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::clpi::{ClipInfo, ClipStream};
use crate::mpls::Playlist;
use crate::ts::{self, PidSizes, Progress, ScanMode};
use crate::{Codec, Error};

/// Playlist più corte di questa soglia sono quasi sempre menu, avvisi o trailer.
pub const MIN_MAIN_TITLE_SECS: f64 = 10.0 * 60.0;

#[derive(Debug, Clone, Serialize)]
pub struct Disc {
    pub root: PathBuf,
    pub titles: Vec<Title>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Title {
    /// Nome del file, ad esempio "00800.mpls".
    pub name: String,
    pub playlist: Playlist,
    /// Somma delle dimensioni dei file `.m2ts` usati (se presenti su disco).
    pub size_bytes: u64,
}

impl Disc {
    /// Apre una cartella che contiene `BDMV/` oppure la cartella `BDMV` stessa.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let bdmv = if path.join("BDMV").is_dir() {
            path.join("BDMV")
        } else {
            path.to_path_buf()
        };
        let playlist_dir = bdmv.join("PLAYLIST");
        let stream_dir = bdmv.join("STREAM");

        let mut titles = Vec::new();
        for entry in std::fs::read_dir(&playlist_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".mpls") {
                continue;
            }
            // Una playlist illeggibile non deve bloccare l'analisi delle altre.
            let Ok(playlist) = Playlist::from_file(entry.path()) else {
                continue;
            };
            let size_bytes = playlist
                .items
                .iter()
                .filter_map(|i| std::fs::metadata(stream_dir.join(format!("{}.m2ts", i.clip))).ok())
                .map(|m| m.len())
                .sum();
            titles.push(Title {
                name,
                playlist,
                size_bytes,
            });
        }
        titles.sort_by(|a, b| {
            b.playlist
                .duration_ticks()
                .cmp(&a.playlist.duration_ticks())
        });
        Ok(Self { root: bdmv, titles })
    }

    /// Il titolo principale: il più lungo sopra la soglia minima.
    pub fn main_title(&self) -> Option<&Title> {
        self.titles
            .iter()
            .find(|t| t.playlist.duration_secs() >= MIN_MAIN_TITLE_SECS)
            .or_else(|| self.titles.first())
    }
}

/// Risultato della misura di un titolo: byte per PID e stream dichiarati nei CLPI.
#[derive(Debug, Clone)]
pub struct TitleAnalysis {
    pub sizes: PidSizes,
    /// Tutti gli stream del primo clip, compresi quelli che la playlist non elenca
    /// (ad esempio il layer di miglioramento Dolby Vision).
    pub clip_streams: Vec<ClipStream>,
}

impl TitleAnalysis {
    /// PID di un secondo flusso video HEVC: sui dischi UHD è di solito il layer
    /// Dolby Vision (FEL/MEL), che si può togliere tenendo la base HDR10.
    pub fn extra_video_pids(&self, main_video_pid: Option<u16>) -> Vec<u16> {
        self.clip_streams
            .iter()
            .filter(|s| s.codec == Codec::Hevc && Some(s.pid) != main_video_pid)
            .map(|s| s.pid)
            .collect()
    }
}

impl Disc {
    pub fn clip_path(&self, clip: &str) -> PathBuf {
        self.root.join("STREAM").join(format!("{clip}.m2ts"))
    }

    pub fn clip_info_path(&self, clip: &str) -> PathBuf {
        self.root.join("CLIPINF").join(format!("{clip}.clpi"))
    }

    /// File `.m2ts` di un titolo, nell'ordine di riproduzione.
    pub fn title_files(&self, title: &Title) -> Vec<PathBuf> {
        title
            .playlist
            .items
            .iter()
            .map(|i| self.clip_path(&i.clip))
            .collect()
    }

    /// Misura quanto pesa ogni traccia del titolo. Ogni file viene letto una sola
    /// volta anche se la playlist lo usa più volte.
    pub fn analyze(
        &self,
        title: &Title,
        mode: ScanMode,
        progress: &Progress,
    ) -> Result<TitleAnalysis, Error> {
        use std::collections::BTreeMap;
        use std::sync::atomic::Ordering;

        let files = self.title_files(title);
        let mut unique: Vec<&PathBuf> = files.iter().collect();
        unique.sort();
        unique.dedup();
        let total: u64 = unique
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| ts::planned_read(m.len(), mode))
            .sum();
        progress.total.store(total, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);

        let mut cache: BTreeMap<&PathBuf, PidSizes> = BTreeMap::new();
        for f in &unique {
            cache.insert(f, ts::scan_file(f, mode, progress)?);
        }
        let mut sizes = PidSizes::default();
        for f in &files {
            sizes.merge(&cache[f]);
        }

        let clip_streams = title
            .playlist
            .items
            .first()
            .and_then(|i| ClipInfo::from_file(self.clip_info_path(&i.clip)).ok())
            .map(|c| c.streams)
            .unwrap_or_default();
        Ok(TitleAnalysis {
            sizes,
            clip_streams,
        })
    }
}
