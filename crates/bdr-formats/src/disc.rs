//! Analisi di una cartella Blu-ray in chiaro.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::mpls::Playlist;
use crate::Error;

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
