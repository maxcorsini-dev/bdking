//! Analisi di una cartella Blu-ray in chiaro.
//!
//! Molti dischi recenti contengono decine o centinaia di playlist "esca" che
//! usano gli stessi clip in ordine diverso. Per questo:
//! - ogni playlist usa solo il pezzo di clip tra `in_time` e `out_time`, e le
//!   dimensioni vengono calcolate in proporzione;
//! - la scelta del titolo principale usa più criteri, e l'utente può sempre
//!   scegliere a mano.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::clpi::{ClipInfo, ClipStream};
use crate::mpls::{PlayItem, Playlist};
use crate::ts::{self, PidSizes, Progress, ScanMode};
use crate::{ticks_to_secs, Codec, Error};

/// Playlist più corte di questa soglia sono quasi sempre menu, avvisi o trailer.
pub const MIN_MAIN_TITLE_SECS: f64 = 10.0 * 60.0;
/// Oltre questa durata una playlist è quasi sempre un "loop" esca.
pub const MAX_MAIN_TITLE_SECS: f64 = 5.0 * 3600.0;

/// Dati di un clip letti una volta sola all'apertura del disco.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClipMeta {
    pub size_bytes: u64,
    pub start: Option<u32>,
    pub end: Option<u32>,
}

impl ClipMeta {
    /// Frazione del clip usata da un PlayItem (1 se non si sa).
    pub fn fraction(&self, item: &PlayItem) -> f64 {
        match (self.start, self.end) {
            (Some(a), Some(b)) if b > a => {
                (item.duration_ticks() as f64 / f64::from(b - a)).clamp(0.0, 1.0)
            }
            _ => 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Disc {
    pub root: PathBuf,
    pub titles: Vec<Title>,
    pub clips: BTreeMap<String, ClipMeta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Title {
    /// Nome del file, ad esempio "00800.mpls".
    pub name: String,
    pub playlist: Playlist,
    /// Byte usati dalla playlist: per ogni pezzo, la parte del clip che usa.
    pub size_bytes: u64,
    /// Lingue delle tracce audio, nell'ordine del disco.
    pub audio_languages: Vec<String>,
    pub subtitle_count: usize,
    /// Lo stesso clip compare più volte: tipico delle playlist esca.
    pub repeats_clips: bool,
    /// Quota di passaggi tra pezzi "in avanti" (clip successivo o stesso clip più avanti).
    pub forward_ratio: f64,
}

/// Un pezzo di file da leggere, nell'ordine di riproduzione.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    pub path: PathBuf,
    pub in_secs: f64,
    pub out_secs: f64,
    /// Inizio e fine del clip intero (dal CLPI), sullo stesso orologio.
    pub clip_start_secs: Option<f64>,
    pub clip_end_secs: Option<f64>,
}

impl Title {
    /// Punteggio usato per proporre il titolo principale.
    pub fn score(&self) -> f64 {
        let d = self.playlist.duration_secs();
        if !(MIN_MAIN_TITLE_SECS..=MAX_MAIN_TITLE_SECS).contains(&d) {
            return d / MAX_MAIN_TITLE_SECS; // sempre sotto i candidati veri
        }
        let mut s = 1000.0;
        if self.repeats_clips {
            s -= 500.0;
        }
        s += 40.0 * self.forward_ratio;
        s += 5.0 * (self.audio_languages.len() + self.subtitle_count) as f64;
        s += d / 600.0; // a parità di tutto, il più lungo
        s
    }

    pub fn is_candidate(&self) -> bool {
        (MIN_MAIN_TITLE_SECS..=MAX_MAIN_TITLE_SECS).contains(&self.playlist.duration_secs())
    }
}

fn clip_number(clip: &str) -> Option<u32> {
    clip.parse().ok()
}

fn describe(name: String, playlist: Playlist, clips: &BTreeMap<String, ClipMeta>) -> Title {
    let size_bytes = playlist
        .items
        .iter()
        .map(|i| {
            let c = clips.get(&i.clip).cloned().unwrap_or_default();
            (c.size_bytes as f64 * c.fraction(i)) as u64
        })
        .sum();
    let mut seen = BTreeSet::new();
    let repeats_clips = !playlist.items.iter().all(|i| seen.insert(i.clip.clone()));
    let steps = playlist.items.len().saturating_sub(1);
    let forward = playlist
        .items
        .windows(2)
        .filter(
            |w| match (clip_number(&w[0].clip), clip_number(&w[1].clip)) {
                (Some(a), Some(b)) if a == b => w[1].in_time >= w[0].out_time,
                (Some(a), Some(b)) => b > a,
                _ => false,
            },
        )
        .count();
    let forward_ratio = if steps == 0 {
        1.0
    } else {
        forward as f64 / steps as f64
    };
    let (audio_languages, subtitle_count) = playlist
        .streams()
        .map(|s| {
            (
                s.audio
                    .iter()
                    .map(|a| a.language.clone().unwrap_or_else(|| "?".into()))
                    .collect(),
                s.subtitles.len(),
            )
        })
        .unwrap_or_default();
    Title {
        name,
        playlist,
        size_bytes,
        audio_languages,
        subtitle_count,
        repeats_clips,
        forward_ratio,
    }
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

        let mut playlists = Vec::new();
        for entry in std::fs::read_dir(bdmv.join("PLAYLIST"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".mpls") {
                continue;
            }
            // Una playlist illeggibile non deve bloccare l'analisi delle altre.
            if let Ok(playlist) = Playlist::from_file(entry.path()) {
                playlists.push((name, playlist));
            }
        }

        let mut clips = BTreeMap::new();
        for (_, pl) in &playlists {
            for item in &pl.items {
                clips.entry(item.clip.clone()).or_insert_with(|| {
                    let size_bytes =
                        std::fs::metadata(bdmv.join("STREAM").join(format!("{}.m2ts", item.clip)))
                            .map(|m| m.len())
                            .unwrap_or(0);
                    let info = ClipInfo::from_file(
                        bdmv.join("CLIPINF").join(format!("{}.clpi", item.clip)),
                    )
                    .ok();
                    ClipMeta {
                        size_bytes,
                        start: info.as_ref().and_then(|c| c.presentation_start),
                        end: info.as_ref().and_then(|c| c.presentation_end),
                    }
                });
            }
        }

        let mut titles: Vec<Title> = playlists
            .into_iter()
            .map(|(n, p)| describe(n, p, &clips))
            .collect();
        titles.sort_by(|a, b| {
            b.score()
                .total_cmp(&a.score())
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(Self {
            root: bdmv,
            titles,
            clips,
        })
    }

    /// Il titolo proposto come film: quello con il punteggio più alto.
    pub fn main_title(&self) -> Option<&Title> {
        self.titles.first()
    }

    pub fn clip_path(&self, clip: &str) -> PathBuf {
        self.root.join("STREAM").join(format!("{clip}.m2ts"))
    }

    pub fn clip_info_path(&self, clip: &str) -> PathBuf {
        self.root.join("CLIPINF").join(format!("{clip}.clpi"))
    }

    pub fn playlist_path(&self, title: &Title) -> PathBuf {
        self.root.join("PLAYLIST").join(&title.name)
    }

    /// Pezzi di file del titolo, nell'ordine di riproduzione, con inizio e fine in
    /// secondi sull'orologio del file (come li legge FFmpeg).
    pub fn segments(&self, title: &Title) -> Vec<Segment> {
        title
            .playlist
            .items
            .iter()
            .map(|i| {
                let meta = self.clips.get(&i.clip);
                Segment {
                    path: self.clip_path(&i.clip),
                    in_secs: ticks_to_secs(u64::from(i.in_time)),
                    out_secs: ticks_to_secs(u64::from(i.out_time)),
                    clip_start_secs: meta
                        .and_then(|m| m.start)
                        .map(|s| ticks_to_secs(u64::from(s))),
                    clip_end_secs: meta
                        .and_then(|m| m.end)
                        .map(|s| ticks_to_secs(u64::from(s))),
                }
            })
            .collect()
    }

    /// Misura quanto pesa ogni traccia del titolo. Ogni file viene letto una sola
    /// volta; ogni pezzo conta in proporzione alla parte di clip che usa.
    pub fn analyze(
        &self,
        title: &Title,
        mode: ScanMode,
        progress: &Progress,
    ) -> Result<TitleAnalysis, Error> {
        use std::sync::atomic::Ordering;

        let unique: BTreeSet<&str> = title
            .playlist
            .items
            .iter()
            .map(|i| i.clip.as_str())
            .collect();
        let total: u64 = unique
            .iter()
            .filter_map(|c| std::fs::metadata(self.clip_path(c)).ok())
            .map(|m| ts::planned_read(m.len(), mode))
            .sum();
        progress.total.store(total, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);

        let mut cache: BTreeMap<&str, PidSizes> = BTreeMap::new();
        for c in &unique {
            cache.insert(c, ts::scan_file(&self.clip_path(c), mode, progress)?);
        }
        let mut sizes = PidSizes::default();
        for item in &title.playlist.items {
            let f = self
                .clips
                .get(&item.clip)
                .map(|c| c.fraction(item))
                .unwrap_or(1.0);
            sizes.merge_scaled(&cache[item.clip.as_str()], f);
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
