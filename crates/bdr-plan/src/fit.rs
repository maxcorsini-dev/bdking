//! "Entra o no?": confronta lo spazio misurato delle tracce scelte con il
//! supporto di destinazione e decide se basta una copia diretta (remux) o se
//! serve ricodificare il video.

use serde::Serialize;

use crate::{Target, M2TS_OVERHEAD};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TrackKind {
    Video,
    /// Secondo flusso video, ad esempio il layer Dolby Vision dei dischi UHD.
    ExtraVideo,
    Audio,
    Subtitle,
    /// Tabelle del flusso (PAT, PMT, PCR...) o flussi non elencati nella
    /// playlist (menu, commenti...): contano solo se `keep`.
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct Track {
    pub pid: u16,
    pub kind: TrackKind,
    pub label: String,
    pub language: Option<String>,
    /// Byte misurati nel disco di partenza (pacchetti da 192 byte inclusi).
    pub bytes: u64,
    pub keep: bool,
    /// Se impostato, la traccia audio viene convertita a questo bitrate (kbit/s).
    pub convert_kbps: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FitInput {
    pub target: Target,
    pub reserve_fraction: f64,
    pub duration_secs: f64,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Severity {
    /// Meno del 25% di bitrate in meno: differenza difficile da notare.
    Light,
    /// Tra il 25% e il 45%.
    Medium,
    /// Oltre il 45%: perdita visibile su scene complesse.
    Strong,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Verdict {
    /// Copia diretta: qualità identica all'originale.
    Fits { free_bytes: u64 },
    /// Serve ricodificare il video al bitrate indicato.
    NeedsReencode {
        video_kbps: u32,
        original_video_kbps: u32,
        reduction: f64,
        severity: Severity,
    },
    /// Anche senza video le altre tracce non entrano.
    Impossible,
}

#[derive(Debug, Clone, Serialize)]
pub struct FitReport {
    pub capacity_bytes: u64,
    pub usable_bytes: u64,
    pub original_bytes: u64,
    /// Dimensione stimata con le scelte attuali senza ricodificare il video.
    pub remux_bytes: u64,
    pub video_bytes: u64,
    pub audio_bytes: u64,
    pub subtitle_bytes: u64,
    pub other_bytes: u64,
    /// Byte tolti rispetto all'originale (tracce rimosse e audio convertito).
    pub removed_bytes: u64,
    pub verdict: Verdict,
}

impl FitReport {
    /// Bitrate massimo del video nello spazio lasciato dalle altre tracce.
    pub fn available_video_kbps(&self, duration_secs: f64) -> u32 {
        let others = self.audio_bytes + self.subtitle_bytes + self.other_bytes;
        let free = self.usable_bytes.saturating_sub(others);
        (free as f64 * 8.0 / M2TS_OVERHEAD / duration_secs / 1000.0) as u32
    }
}

impl Track {
    /// Byte che la traccia occuperà nel risultato, video escluso dalla ricodifica.
    pub fn output_bytes(&self, duration_secs: f64) -> u64 {
        if !self.keep {
            return 0;
        }
        match self.convert_kbps {
            Some(kbps) => (f64::from(kbps) * 1000.0 / 8.0 * duration_secs * M2TS_OVERHEAD) as u64,
            None => self.bytes,
        }
    }
}

pub fn fit(input: &FitInput) -> FitReport {
    let capacity_bytes = input.target.capacity_bytes();
    let usable_bytes =
        (capacity_bytes as f64 * (1.0 - input.reserve_fraction.clamp(0.0, 0.5))) as u64;
    let d = input.duration_secs;

    let sum = |kinds: &[TrackKind]| -> u64 {
        input
            .tracks
            .iter()
            .filter(|t| kinds.contains(&t.kind))
            .map(|t| t.output_bytes(d))
            .sum()
    };
    let video_bytes = sum(&[TrackKind::Video, TrackKind::ExtraVideo]);
    let audio_bytes = sum(&[TrackKind::Audio]);
    let subtitle_bytes = sum(&[TrackKind::Subtitle]);
    let other_bytes = sum(&[TrackKind::Other]);
    let original_bytes: u64 = input.tracks.iter().map(|t| t.bytes).sum();
    let remux_bytes = video_bytes + audio_bytes + subtitle_bytes + other_bytes;
    let removed_bytes = original_bytes.saturating_sub(remux_bytes);

    let verdict = if remux_bytes <= usable_bytes {
        Verdict::Fits {
            free_bytes: usable_bytes - remux_bytes,
        }
    } else {
        let non_video = audio_bytes + subtitle_bytes + other_bytes;
        if non_video >= usable_bytes || d <= 0.0 {
            Verdict::Impossible
        } else {
            let to_kbps = |bytes: u64| (bytes as f64 * 8.0 / M2TS_OVERHEAD / d / 1000.0) as u32;
            let video_kbps = to_kbps(usable_bytes - non_video);
            let original_video_kbps = to_kbps(video_bytes);
            let reduction = 1.0 - f64::from(video_kbps) / f64::from(original_video_kbps.max(1));
            let severity = if reduction < 0.25 {
                Severity::Light
            } else if reduction < 0.45 {
                Severity::Medium
            } else {
                Severity::Strong
            };
            Verdict::NeedsReencode {
                video_kbps,
                original_video_kbps,
                reduction,
                severity,
            }
        }
    };

    FitReport {
        capacity_bytes,
        usable_bytes,
        original_bytes,
        remux_bytes,
        video_bytes,
        audio_bytes,
        subtitle_bytes,
        other_bytes,
        removed_bytes,
        verdict,
    }
}

/// Copia delle scelte che tiene solo audio e sottotitoli nelle lingue indicate
/// (la prima traccia audio, di solito la lingua originale, resta sempre).
pub fn keep_only_languages(input: &FitInput, languages: &[&str]) -> FitInput {
    let mut out = input.clone();
    let first_audio = out.tracks.iter().position(|t| t.kind == TrackKind::Audio);
    for (i, t) in out.tracks.iter_mut().enumerate() {
        if matches!(t.kind, TrackKind::Audio | TrackKind::Subtitle) {
            let lang_ok = t
                .language
                .as_deref()
                .is_some_and(|l| languages.contains(&l));
            t.keep = lang_ok || Some(i) == first_audio;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const SECS: f64 = 2.0 * 3600.0 + 20.0 * 60.0;

    fn track(pid: u16, kind: TrackKind, lang: Option<&str>, gb: f64) -> Track {
        Track {
            pid,
            kind,
            label: String::new(),
            language: lang.map(String::from),
            bytes: (gb * GB as f64) as u64,
            keep: true,
            convert_kbps: None,
        }
    }

    /// Un UHD tipico su BD-100: video 62 GB, Atmos inglese 7 GB, sei doppiaggi.
    fn uhd() -> FitInput {
        FitInput {
            target: Target::Bd50,
            reserve_fraction: 0.02,
            duration_secs: SECS,
            tracks: vec![
                track(0x1011, TrackKind::Video, None, 62.0),
                track(0x1100, TrackKind::Audio, Some("eng"), 7.0),
                track(0x1101, TrackKind::Audio, Some("ita"), 1.0),
                track(0x1102, TrackKind::Audio, Some("fra"), 1.0),
                track(0x1103, TrackKind::Audio, Some("deu"), 1.0),
                track(0x1104, TrackKind::Audio, Some("spa"), 1.0),
                track(0x1105, TrackKind::Audio, Some("jpn"), 1.0),
                track(0x1200, TrackKind::Subtitle, Some("ita"), 0.05),
                track(0x1201, TrackKind::Subtitle, Some("eng"), 0.05),
                track(0x0000, TrackKind::Other, None, 0.2),
            ],
        }
    }

    #[test]
    fn full_uhd_does_not_fit_bd50() {
        let r = fit(&uhd());
        assert!(matches!(r.verdict, Verdict::NeedsReencode { .. }));
        assert_eq!(r.removed_bytes, 0);
    }

    #[test]
    fn removing_languages_is_not_enough_when_video_is_huge() {
        let r = fit(&keep_only_languages(&uhd(), &["ita"]));
        // 62 + 7 + 1 + 0.05 + 0.2 = 70 GB: ancora troppo, ma la ricodifica è più leggera.
        let Verdict::NeedsReencode { reduction, .. } = r.verdict else {
            panic!("{:?}", r.verdict)
        };
        let full = fit(&uhd());
        let Verdict::NeedsReencode {
            reduction: full_reduction,
            ..
        } = full.verdict
        else {
            panic!()
        };
        assert!(reduction < full_reduction);
    }

    #[test]
    fn smaller_uhd_fits_after_dropping_languages() {
        let mut input = uhd();
        input.tracks[0].bytes = 40 * GB;
        assert!(matches!(fit(&input).verdict, Verdict::NeedsReencode { .. }));
        let only_ita = keep_only_languages(&input, &["ita"]);
        assert!(
            matches!(fit(&only_ita).verdict, Verdict::Fits { .. }),
            "{:?}",
            fit(&only_ita).verdict
        );
        // La traccia inglese (prima audio, lingua originale) resta.
        assert!(only_ita.tracks[1].keep);
        assert!(!only_ita.tracks[2].keep || only_ita.tracks[2].language.as_deref() == Some("ita"));
        assert!(!only_ita.tracks[3].keep);
    }

    #[test]
    fn converting_hd_audio_saves_space() {
        let mut input = uhd();
        let before = fit(&input).remux_bytes;
        input.tracks[1].convert_kbps = Some(640);
        let after = fit(&input).remux_bytes;
        // 7 GB di Atmos contro circa 0,7 GB di AC3 640k su 2h20.
        assert!(before - after > 6 * GB);
    }

    #[test]
    fn severity_grows_with_reduction() {
        let mut input = uhd();
        input.tracks[0].bytes = 52 * GB;
        let light = fit(&keep_only_languages(&input, &["ita"]));
        let Verdict::NeedsReencode { severity, .. } = light.verdict else {
            panic!("{:?}", light.verdict)
        };
        assert_eq!(severity, Severity::Light);
        input.tracks[0].bytes = 95 * GB;
        let strong = fit(&input);
        let Verdict::NeedsReencode { severity, .. } = strong.verdict else {
            panic!()
        };
        assert_eq!(severity, Severity::Strong);
    }

    #[test]
    fn impossible_when_audio_alone_overflows() {
        let mut input = uhd();
        input.target = Target::Bd5;
        assert_eq!(fit(&input).verdict, Verdict::Impossible);
    }
}
