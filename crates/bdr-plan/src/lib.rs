//! Calcolo del bitrate video per far entrare un titolo in un supporto.
//!
//! I coefficienti di overhead sono stime iniziali: la fase 0 del piano li
//! confronterà con i risultati reali di BD-Rebuilder e li correggerà.

pub mod fit;

use serde::{Deserialize, Serialize};

/// Supporti di destinazione. Le capacità sono quelle nominali in byte.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Target {
    /// BD-R XL a tre strati.
    Bd100,
    Bd50,
    Bd25,
    /// Struttura Blu-ray su DVD a doppio strato.
    Bd9,
    /// Struttura Blu-ray su DVD a singolo strato.
    Bd5,
    Custom {
        bytes: u64,
    },
}

impl Target {
    pub const PRESETS: [Target; 4] = [Target::Bd25, Target::Bd9, Target::Bd5, Target::Bd50];

    pub fn capacity_bytes(self) -> u64 {
        match self {
            Target::Bd100 => 100_103_356_416,
            Target::Bd50 => 50_050_629_632,
            Target::Bd25 => 25_025_314_816,
            Target::Bd9 => 8_543_666_176,
            Target::Bd5 => 4_700_372_992,
            Target::Custom { bytes } => bytes,
        }
    }

    pub fn label(self) -> String {
        match self {
            Target::Bd100 => "BD-100 (XL)".into(),
            Target::Bd50 => "BD-50".into(),
            Target::Bd25 => "BD-25".into(),
            Target::Bd9 => "BD-9 (DVD DL)".into(),
            Target::Bd5 => "BD-5 (DVD)".into(),
            Target::Custom { bytes } => format!("{:.2} GB", bytes as f64 / 1e9),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanInput {
    pub target: Target,
    pub duration_secs: f64,
    /// Bitrate delle tracce audio tenute, già convertite, in kbit/s.
    pub audio_kbps: Vec<u32>,
    /// Numero di tracce di sottotitoli PGS tenute.
    pub subtitle_tracks: u32,
    /// Spazio da lasciare libero per file di struttura, menu ed errori di stima.
    pub reserve_fraction: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub video_kbps: u32,
    pub audio_kbps_total: u32,
    pub usable_bytes: u64,
    pub warning: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum PlanError {
    #[error("la durata deve essere maggiore di zero")]
    NoDuration,
    #[error("audio e sottotitoli da soli non entrano nel supporto: togliere qualche traccia")]
    DoesNotFit,
}

/// Overhead del contenitore M2TS: pacchetti da 192 byte che trasportano 184 byte utili.
const M2TS_OVERHEAD: f64 = 192.0 / 184.0;
/// Stima prudente per un flusso di sottotitoli PGS.
const PGS_KBPS: f64 = 40.0;
/// Sotto questo bitrate un 1080p H.264 perde visibilmente qualità.
const LOW_VIDEO_KBPS: u32 = 4_000;

pub fn plan(input: &PlanInput) -> Result<Plan, PlanError> {
    if input.duration_secs.is_nan() || input.duration_secs <= 0.0 {
        return Err(PlanError::NoDuration);
    }
    let usable_bytes = (input.target.capacity_bytes() as f64
        * (1.0 - input.reserve_fraction.clamp(0.0, 0.5))) as u64;
    let payload_bits = usable_bytes as f64 * 8.0 / M2TS_OVERHEAD;
    let audio_kbps_total: u32 = input.audio_kbps.iter().sum();
    let other_bits = (f64::from(audio_kbps_total) + PGS_KBPS * f64::from(input.subtitle_tracks))
        * 1000.0
        * input.duration_secs;
    let video_bits = payload_bits - other_bits;
    if video_bits <= 0.0 {
        return Err(PlanError::DoesNotFit);
    }
    let video_kbps = (video_bits / input.duration_secs / 1000.0).floor() as u32;
    let warning = (video_kbps < LOW_VIDEO_KBPS).then(|| {
        format!("bitrate video basso ({video_kbps} kbit/s): valutare un supporto più grande o HEVC")
    });
    Ok(Plan {
        video_kbps,
        audio_kbps_total,
        usable_bytes,
        warning,
    })
}

/// Il limite di bitrate video dello standard Blu-ray (40 Mbit/s per H.264).
pub const BD_MAX_VIDEO_KBPS: u32 = 40_000;

/// Bitrate da usare davvero: quello calcolato, limitato al massimo dello standard.
pub fn clamp_to_spec(kbps: u32) -> u32 {
    kbps.min(BD_MAX_VIDEO_KBPS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(target: Target, secs: f64, audio: &[u32]) -> PlanInput {
        PlanInput {
            target,
            duration_secs: secs,
            audio_kbps: audio.to_vec(),
            subtitle_tracks: 1,
            reserve_fraction: 0.02,
        }
    }

    #[test]
    fn two_hour_movie_on_bd25_gets_a_high_bitrate() {
        let p = plan(&input(Target::Bd25, 7200.0, &[640, 640])).unwrap();
        // 25 GB in 2 ore lasciano circa 25-26 Mbit/s al video.
        assert!((24_000..28_000).contains(&p.video_kbps), "{}", p.video_kbps);
        assert!(p.warning.is_none());
    }

    #[test]
    fn bd5_is_tight_and_warns() {
        let p = plan(&input(Target::Bd5, 9000.0, &[640])).unwrap();
        assert!(p.video_kbps < LOW_VIDEO_KBPS);
        assert!(p.warning.is_some());
    }

    #[test]
    fn total_never_exceeds_capacity() {
        for t in Target::PRESETS {
            let i = input(t, 5400.0, &[448]);
            let p = plan(&i).unwrap();
            let bits =
                (f64::from(p.video_kbps) + 448.0 + PGS_KBPS) * 1000.0 * 5400.0 * M2TS_OVERHEAD;
            assert!(bits / 8.0 <= t.capacity_bytes() as f64);
        }
    }

    #[test]
    fn errors() {
        assert_eq!(
            plan(&input(Target::Bd25, 0.0, &[])).unwrap_err(),
            PlanError::NoDuration
        );
        assert_eq!(
            plan(&input(Target::Bd5, 7200.0, &[50_000])).unwrap_err(),
            PlanError::DoesNotFit
        );
    }

    #[test]
    fn clamps_to_bluray_limit() {
        assert_eq!(clamp_to_spec(55_000), BD_MAX_VIDEO_KBPS);
        assert_eq!(clamp_to_spec(20_000), 20_000);
    }
}
