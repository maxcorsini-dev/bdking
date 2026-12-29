//! Da un file MKV a un disco Blu-ray.
//!
//! Un MKV può contenere quasi qualsiasi cosa, un Blu-ray no: qui si legge il
//! file con ffprobe, si controlla cosa va bene com'è e cosa va convertito, e si
//! prepara il lavoro.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use bdr_formats::mkv::{MkvTrack, MkvTrackType};
use bdr_formats::Codec;
use bdr_tools::Tool;
use serde::Deserialize;

use crate::{
    hdr, AudioCodec, AudioTrack, Encoder, Frame, HdrMeta, JobSpec, MkvSource, Output, Reencode,
    SubtitleTrack, TextSubtitle, VideoCodec, VideoTrack, X26X_PRESETS,
};

/// Distanza massima tra fotogrammi chiave prevista dal Blu-ray, con un po' di margine.
const MAX_KEYFRAME_GAP_SECS: f64 = 2.1;
/// Quanto video si legge per misurare la distanza tra i fotogrammi chiave.
const KEYFRAME_WINDOW_SECS: f64 = 30.0;
/// Anticipo sul video che non vale la pena correggere: meno di un fotogramma.
const MAX_EARLY_SECS: f64 = 0.02;
/// Capitoli messi a intervalli regolari quando il file non ne ha.
const AUTO_CHAPTER_SECS: f64 = 600.0;

/// Cadenze del Blu-ray: valore e nome usato da tsMuxeR.
const RATES: [(f64, &str); 6] = [
    (24000.0 / 1001.0, "23.976"),
    (24.0, "24"),
    (25.0, "25"),
    (30000.0 / 1001.0, "29.97"),
    (50.0, "50"),
    (60000.0 / 1001.0, "59.94"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct MkvVideo {
    pub number: u16,
    /// Nome del codec secondo FFmpeg, ad esempio "h264".
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// Rapporto d'aspetto dei pixel (1 per i pixel quadrati).
    pub sar: f64,
    pub fps: f64,
    pub variable_fps: bool,
    pub interlaced: bool,
    pub pix_fmt: String,
    pub level: i64,
    pub hdr: Option<HdrMeta>,
    pub dolby_vision_profile: Option<u64>,
    /// Distanza massima misurata tra due fotogrammi chiave.
    pub keyframe_gap_secs: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MkvAudio {
    pub number: u16,
    pub codec: String,
    /// Codec equivalente del Blu-ray, se c'è.
    pub disc_codec: Option<Codec>,
    pub channels: u32,
    pub sample_rate: u32,
    /// Comincia prima del video, quindi l'inizio va tagliato.
    pub early: bool,
    pub language: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleKind {
    /// Già nel formato grafico del Blu-ray.
    Pgs,
    /// Testo, da disegnare durante la creazione del disco.
    Text(TextSubtitle),
    /// Formato che bdking non sa convertire (ad esempio VobSub dei DVD).
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MkvSubtitle {
    pub number: u16,
    pub codec: String,
    pub kind: SubtitleKind,
    pub forced: bool,
    pub language: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MkvInfo {
    pub path: PathBuf,
    pub file_bytes: u64,
    pub duration_secs: f64,
    pub chapters_secs: Vec<f64>,
    pub video: MkvVideo,
    pub audio: Vec<MkvAudio>,
    pub subtitles: Vec<MkvSubtitle>,
    /// Numero MKV e indice FFmpeg di ogni traccia.
    pub indexes: Vec<(u16, usize)>,
    /// Inizio del file e di ogni traccia, in secondi.
    pub start_secs: f64,
    pub track_starts: Vec<(u16, f64)>,
    /// Byte per numero di traccia dalle statistiche del file, se sono credibili.
    pub sizes: Option<BTreeMap<u64, u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Il risultato sarebbe sbagliato anche ricodificando.
    Blocked,
    /// Il video va ricodificato.
    Reencode,
    /// Si può copiare, ma qualche lettore potrebbe non gradire.
    Advice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub text: String,
}

// ---- Lettura con ffprobe ----

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    chapters: Vec<ProbeChapter>,
    #[serde(default)]
    format: ProbeFormat,
}

#[derive(Deserialize, Default)]
struct ProbeFormat {
    start_time: Option<String>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct ProbeChapter {
    start_time: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ProbeStream {
    index: usize,
    codec_name: String,
    codec_type: String,
    profile: String,
    width: u32,
    height: u32,
    sample_aspect_ratio: String,
    pix_fmt: String,
    level: i64,
    field_order: String,
    color_transfer: String,
    start_time: Option<String>,
    r_frame_rate: String,
    avg_frame_rate: String,
    sample_rate: String,
    channels: u32,
    disposition: BTreeMap<String, i64>,
    tags: BTreeMap<String, String>,
    side_data_list: Vec<serde_json::Value>,
}

impl ProbeStream {
    fn flag(&self, name: &str) -> bool {
        self.disposition.get(name).is_some_and(|v| *v != 0)
    }

    fn tag(&self, name: &str) -> Option<String> {
        self.tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    }

    /// `NUMBER_OF_BYTES` scritto da mkvmerge, a volte con la lingua in coda.
    fn stat_bytes(&self) -> Option<u64> {
        self.tags
            .iter()
            .find(|(k, _)| k.starts_with("NUMBER_OF_BYTES"))
            .and_then(|(_, v)| v.parse().ok())
    }
}

fn ratio(s: &str, sep: char) -> Option<f64> {
    let (n, d) = s.split_once(sep)?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (n > 0.0 && d > 0.0).then_some(n / d)
}

fn parse_secs(s: &Option<String>) -> Option<f64> {
    s.as_ref()?.parse().ok()
}

fn probe_args(path: &Path) -> Vec<String> {
    [
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_streams",
        "-show_chapters",
        "-show_format",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([path.to_string_lossy().into_owned()])
    .collect()
}

fn keyframe_args(path: &Path, index: usize, start: f64) -> Vec<String> {
    vec![
        "-v".into(),
        "error".into(),
        "-select_streams".into(),
        index.to_string(),
        "-show_entries".into(),
        "packet=pts_time,flags".into(),
        "-read_intervals".into(),
        format!("{start:.3}%+{KEYFRAME_WINDOW_SECS}"),
        "-of".into(),
        "csv=p=0".into(),
        path.to_string_lossy().into_owned(),
    ]
}

/// Distanza massima tra fotogrammi chiave nelle righe `tempo,opzioni` di ffprobe.
fn parse_keyframe_gap(csv: &str) -> Option<f64> {
    let packets: Vec<(f64, bool)> = csv
        .lines()
        .filter_map(|l| {
            let (t, flags) = l.split_once(',')?;
            Some((t.trim().parse().ok()?, flags.starts_with('K')))
        })
        .collect();
    let last = packets.iter().map(|p| p.0).fold(f64::MIN, f64::max);
    let mut keys: Vec<f64> = packets.iter().filter(|p| p.1).map(|p| p.0).collect();
    if keys.is_empty() {
        return None;
    }
    // Anche il tratto dopo l'ultimo fotogramma chiave conta.
    keys.push(last);
    Some(keys.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max))
}

fn run_ffprobe(args: &[String]) -> Result<String, String> {
    let program = bdr_tools::find(Tool::Ffprobe).ok_or("ffprobe non trovato")?;
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn disc_audio_codec(s: &ProbeStream) -> Option<Codec> {
    Some(match s.codec_name.as_str() {
        "ac3" => Codec::Ac3,
        "eac3" => Codec::Eac3,
        "truehd" => Codec::TrueHd,
        "dts" if s.profile.starts_with("DTS-HD MA") => Codec::DtsHdMa,
        "dts" if s.profile.starts_with("DTS-HD HRA") => Codec::DtsHdHra,
        // DTS Express non può essere la traccia principale di un disco.
        "dts" if s.profile.contains("Express") => return None,
        "dts" => Codec::Dts,
        _ => return None,
    })
}

fn subtitle_kind(codec: &str) -> SubtitleKind {
    match codec {
        "hdmv_pgs_subtitle" => SubtitleKind::Pgs,
        "subrip" | "srt" => SubtitleKind::Text(TextSubtitle::Srt),
        "ass" | "ssa" | "webvtt" | "mov_text" | "text" => SubtitleKind::Text(TextSubtitle::Styled),
        _ => SubtitleKind::Unsupported,
    }
}

/// Costruisce la descrizione del file dall'uscita di ffprobe e dall'elenco delle
/// tracce letto dal file stesso.
fn parse_probe(
    path: &Path,
    file_bytes: u64,
    json: &str,
    tracks: &[MkvTrack],
) -> Result<MkvInfo, String> {
    let p: Probe = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let start_secs = parse_secs(&p.format.start_time).unwrap_or(0.0);
    let duration_secs = p
        .format
        .duration
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| *d > 0.0)
        .ok_or("durata non indicata")?;

    // FFmpeg elenca le tracce nell'ordine del file; allegati e copertine a parte.
    let streams: Vec<&ProbeStream> = p
        .streams
        .iter()
        .filter(|s| {
            matches!(s.codec_type.as_str(), "video" | "audio" | "subtitle")
                && !s.flag("attached_pic")
        })
        .collect();
    let tracks: Vec<&MkvTrack> = tracks
        .iter()
        .filter(|t| t.kind != MkvTrackType::Other)
        .collect();
    let same_kind = |s: &ProbeStream, t: &MkvTrack| {
        matches!(
            (s.codec_type.as_str(), t.kind),
            ("video", MkvTrackType::Video)
                | ("audio", MkvTrackType::Audio)
                | ("subtitle", MkvTrackType::Subtitle)
        )
    };
    if streams.len() != tracks.len() || !streams.iter().zip(&tracks).all(|(s, t)| same_kind(s, t)) {
        return Err("elenco delle tracce non coerente".into());
    }

    let mut video = None;
    let (mut audio, mut subtitles) = (Vec::new(), Vec::new());
    let mut indexes = Vec::new();
    let mut track_starts = Vec::new();
    let mut sizes = BTreeMap::new();
    for (s, t) in streams.iter().zip(&tracks) {
        let number = u16::try_from(t.number).map_err(|_| "numero di traccia troppo grande")?;
        indexes.push((number, s.index));
        if let Some(t) = parse_secs(&s.start_time) {
            track_starts.push((number, t));
        }
        if let Some(b) = s.stat_bytes() {
            sizes.insert(t.number, b);
        }
        let language = s.tag("language").filter(|l| l != "und");
        match t.kind {
            MkvTrackType::Video if video.is_none() => video = Some(parse_video(s, number)?),
            MkvTrackType::Audio => audio.push(MkvAudio {
                number,
                codec: s.codec_name.clone(),
                disc_codec: disc_audio_codec(s),
                channels: s.channels,
                sample_rate: s.sample_rate.parse().unwrap_or(0),
                early: false,
                language,
                title: s.tag("title"),
            }),
            MkvTrackType::Subtitle => subtitles.push(MkvSubtitle {
                number,
                codec: s.codec_name.clone(),
                kind: subtitle_kind(&s.codec_name),
                forced: s.flag("forced"),
                language,
                title: s.tag("title"),
            }),
            _ => {}
        }
    }

    let start = |n: u16| track_starts.iter().find(|(k, _)| *k == n).map(|(_, t)| *t);
    if let Some(v) = video.as_ref().and_then(|v: &MkvVideo| start(v.number)) {
        for a in &mut audio {
            a.early = start(a.number).is_some_and(|t| v - t > MAX_EARLY_SECS);
        }
    }

    // Chi modifica un MKV a volte lascia le statistiche vecchie: si usano solo
    // se ci sono per tutte le tracce e la somma torna con il file.
    let sum: u64 = sizes.values().sum();
    let credible =
        sizes.len() == tracks.len() && (sum as f64 / file_bytes.max(1) as f64 - 1.0).abs() < 0.03;

    let mut chapters_secs: Vec<f64> = p
        .chapters
        .iter()
        .filter_map(|c| c.start_time.parse().ok())
        .filter(|t| (0.0..duration_secs).contains(t))
        .collect();
    if chapters_secs.is_empty() {
        let n = (duration_secs / AUTO_CHAPTER_SECS).ceil().max(1.0) as u32;
        chapters_secs = (0..n).map(|i| f64::from(i) * AUTO_CHAPTER_SECS).collect();
    }

    Ok(MkvInfo {
        path: path.to_path_buf(),
        file_bytes,
        duration_secs,
        chapters_secs,
        video: video.ok_or("il file non contiene video")?,
        audio,
        subtitles,
        indexes,
        start_secs,
        track_starts,
        sizes: credible.then_some(sizes),
    })
}

fn parse_video(s: &ProbeStream, number: u16) -> Result<MkvVideo, String> {
    if s.width == 0 || s.height == 0 {
        return Err("dimensioni del video non indicate".into());
    }
    let interlaced = matches!(s.field_order.as_str(), "tt" | "bb" | "tb" | "bt");
    let (real, avg) = (ratio(&s.r_frame_rate, '/'), ratio(&s.avg_frame_rate, '/'));
    let fps = avg.or(real).ok_or("cadenza del video non indicata")?;
    // Nei video interlacciati FFmpeg può indicare i campi al posto dei fotogrammi.
    let variable_fps = !interlaced && real.is_some_and(|r| (r / fps - 1.0).abs() > 0.01);
    let hdr = (s.color_transfer == "smpte2084").then_some(HdrMeta {
        master_display: None,
        max_cll: None,
    });
    Ok(MkvVideo {
        number,
        codec: s.codec_name.clone(),
        width: s.width,
        height: s.height,
        sar: ratio(&s.sample_aspect_ratio, ':').unwrap_or(1.0),
        fps,
        variable_fps,
        interlaced,
        pix_fmt: s.pix_fmt.clone(),
        level: s.level,
        hdr,
        dolby_vision_profile: s
            .side_data_list
            .iter()
            .find_map(|d| d.get("dv_profile")?.as_u64()),
        keyframe_gap_secs: None,
    })
}

// ---- Compatibilità ----

fn standard_rate(fps: f64) -> Option<&'static str> {
    RATES
        .iter()
        .find(|(v, _)| (v - fps).abs() < 0.005)
        .map(|(_, n)| *n)
}

impl MkvVideo {
    pub fn disc_codec(&self) -> Option<VideoCodec> {
        Some(match self.codec.as_str() {
            "h264" => VideoCodec::Avc,
            "hevc" => VideoCodec::Hevc,
            "vc1" => VideoCodec::Vc1,
            "mpeg2video" => VideoCodec::Mpeg2,
            _ => return None,
        })
    }

    pub fn codec_name(&self) -> String {
        match self.codec.as_str() {
            "h264" => "H.264/AVC".into(),
            "hevc" => "H.265/HEVC".into(),
            "vc1" => "VC-1".into(),
            "mpeg2video" => "MPEG-2".into(),
            other => other.to_uppercase(),
        }
    }

    /// Video oltre il 1080p, che su disco vuol dire Blu-ray UHD.
    pub fn is_uhd(&self) -> bool {
        self.width > 2560 || self.height > 1440
    }

    /// Cosa non va del video per un disco Blu-ray.
    pub fn issues(&self) -> Vec<Issue> {
        let mut out = Vec::new();
        let mut add = |severity, text: String| out.push(Issue { severity, text });
        use Severity::*;

        if self.dolby_vision_profile == Some(5) {
            add(
                Blocked,
                "Il video è in Dolby Vision profilo 5 (streaming), senza base HDR10: su un Blu-ray \
                 i colori sarebbero sbagliati."
                    .into(),
            );
        }
        let codec = self.disc_codec();
        let uhd = self.is_uhd();
        match codec {
            None => add(
                Reencode,
                format!(
                    "Il formato video {} non esiste sui Blu-ray.",
                    self.codec_name()
                ),
            ),
            Some(VideoCodec::Hevc) => {
                if !matches!(self.pix_fmt.as_str(), "yuv420p" | "yuv420p10le") {
                    add(
                        Reencode,
                        format!("Il formato dei colori ({}) non è ammesso.", self.pix_fmt),
                    );
                }
                if self.level > 153 {
                    add(
                        Reencode,
                        "Il livello H.265 supera il 5.1, il massimo dei Blu-ray UHD.".into(),
                    );
                }
                if !uhd {
                    add(
                        Advice,
                        "Il video è in H.265: senza ricodifica il disco va solo sui lettori UHD."
                            .into(),
                    );
                }
            }
            Some(c) => {
                if uhd {
                    add(
                        Reencode,
                        format!(
                            "Sui Blu-ray il 4K è solo in H.265, non in {}.",
                            self.codec_name()
                        ),
                    );
                }
                if self.pix_fmt != "yuv420p" {
                    add(
                        Reencode,
                        format!(
                            "Il video usa un formato dei colori ({}) che i lettori Blu-ray non leggono.",
                            self.pix_fmt
                        ),
                    );
                }
                if c == VideoCodec::Avc && !uhd && self.level > 41 {
                    add(
                        Reencode,
                        format!(
                            "Il livello H.264 è {:.1}: i Blu-ray arrivano al 4.1.",
                            self.level as f64 / 10.0
                        ),
                    );
                }
            }
        }

        let size = (self.width, self.height);
        let sizes: &[(u32, u32)] = if uhd {
            &[(3840, 2160)]
        } else {
            &[
                (1920, 1080),
                (1440, 1080),
                (1280, 720),
                (720, 576),
                (720, 480),
            ]
        };
        if !sizes.contains(&size) {
            add(
                Reencode,
                format!(
                    "Il fotogramma {}x{} non è una misura da Blu-ray: vanno rimesse le bande nere \
                     o va ridimensionato.",
                    size.0, size.1
                ),
            );
        }

        let rate = standard_rate(self.fps);
        if self.variable_fps {
            add(Reencode, "La cadenza dei fotogrammi è variabile.".into());
        } else {
            let ok = match rate {
                Some("23.976" | "24") => true,
                Some("25" | "29.97") => self.interlaced || (uhd && rate == Some("25")),
                Some(_) => uhd || size.1 == 720,
                None => false,
            };
            // 1080p a 25 e 29,97: fuori standard, ma quasi tutti i lettori li leggono.
            let tolerated = !uhd && size.1 != 720 && matches!(rate, Some("25" | "29.97"));
            if !ok {
                add(
                    if tolerated { Advice } else { Reencode },
                    format!(
                        "{:.3} fotogrammi al secondo a {}p non sono previsti dal Blu-ray{}.",
                        self.fps,
                        self.height,
                        if tolerated {
                            ", anche se quasi tutti i lettori li leggono"
                        } else {
                            ""
                        }
                    ),
                );
            }
        }

        if let Some(gap) = self
            .keyframe_gap_secs
            .filter(|g| *g > MAX_KEYFRAME_GAP_SECS)
        {
            add(
                Advice,
                format!(
                    "I fotogrammi chiave distano fino a {gap:.0} secondi (il Blu-ray ne chiede uno \
                     al secondo): su alcuni lettori da tavolo il video può scattare o non partire."
                ),
            );
        }
        out
    }

    pub fn must_reencode(&self) -> bool {
        self.issues()
            .iter()
            .any(|i| i.severity == Severity::Reencode)
    }

    /// Misura, cadenza e formato del video ricodificato.
    fn target(&self, forced: bool, want_720: bool) -> Target {
        let uhd = self.is_uhd();
        let small = !uhd
            && self.width <= 1280
            && self.height <= 720
            && (self.width > 720 || self.height > 576);
        // Il 720p esiste solo a 23,976, 24, 50 e 59,94.
        let rate_720 = standard_rate(self.fps).filter(|r| !matches!(*r, "25" | "29.97"));
        let (width, height, fps) = match rate_720 {
            _ if uhd => (3840, 2160, uhd_rate(self.fps)),
            Some(r) if small || want_720 => (1280, 720, r),
            _ => (1920, 1080, hd_rate(self.fps)),
        };
        Target {
            hevc: uhd || self.hdr.is_some() || (self.codec == "hevc" && !forced),
            uhd,
            fps,
            frame: self.fit_frame(width, height),
        }
    }

    /// Mette il video in un fotogramma standard senza deformarlo, con bande nere.
    fn fit_frame(&self, width: u32, height: u32) -> Frame {
        let shown_w = f64::from(self.width) * self.sar;
        let factor = (f64::from(width) / shown_w).min(f64::from(height) / f64::from(self.height));
        let even = |x: f64| ((x / 2.0).round() as u32 * 2).max(2);
        let square = (self.sar - 1.0).abs() < 0.001;
        // Se mancano pochi pixel bastano le bande: ridimensionare toglie nitidezza.
        let keep = square && (1.0..1.05).contains(&factor) && (self.width | self.height) & 1 == 0;
        let (w, h) = if keep {
            (self.width, self.height)
        } else {
            (
                even(shown_w * factor).min(width),
                even(f64::from(self.height) * factor).min(height),
            )
        };
        let left = (width - w) / 4 * 2;
        let top = (height - h) / 4 * 2;
        Frame {
            scale: ((w, h) != (self.width, self.height) || !square).then_some((w, h)),
            pad: [left, top, width - w - left, height - h - top],
            // La definizione standard usa altri coefficienti di colore.
            to_bt709: self.height <= 576 && self.width <= 1024,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Target {
    hevc: bool,
    uhd: bool,
    fps: &'static str,
    frame: Frame,
}

/// Cadenza più bassa che non perde fotogrammi, tra quelle dell'UHD.
fn uhd_rate(fps: f64) -> &'static str {
    RATES
        .iter()
        .filter(|(_, n)| *n != "29.97")
        .find(|(v, _)| *v >= fps - 0.005)
        .map_or("59.94", |(_, n)| *n)
}

/// Cadenza per il 1080p, che arriva a 29,97: oltre si tiene un fotogramma su due.
fn hd_rate(fps: f64) -> &'static str {
    let fps = if fps > 30.1 { fps / 2.0 } else { fps };
    RATES[..4]
        .iter()
        .find(|(v, _)| *v >= fps - 0.005)
        .map_or("29.97", |(_, n)| *n)
}

impl MkvAudio {
    /// Il Blu-ray non accetta questa traccia: va convertita per forza.
    pub fn must_convert(&self) -> bool {
        self.disc_codec.is_none()
            || !matches!(self.sample_rate, 48_000 | 96_000 | 192_000)
            // Il TrueHD si può tagliare solo ogni decimo di secondo: andrebbe fuori sincrono.
            || (self.early && self.disc_codec == Some(Codec::TrueHd))
    }

    /// Sul Blu-ray il Dolby Digital Plus vuole anche una parte Dolby Digital che
    /// negli MKV di solito manca: senza, molti lettori restano muti.
    pub fn better_converted(&self) -> bool {
        self.disc_codec == Some(Codec::Eac3)
    }

    /// Byte della parte Dolby Digital che si aggiunge al TrueHD.
    pub fn core_bytes(&self, duration_secs: f64) -> u64 {
        if self.disc_codec != Some(Codec::TrueHd) {
            return 0;
        }
        let kbps = crate::truehd::core_kbps(self.channels);
        (f64::from(kbps) * 125.0 * duration_secs) as u64
    }

    /// Velocità del Dolby Digital: per lo stereo bastano 192 kbit/s.
    pub fn ac3_kbps(&self, wanted: u32) -> u32 {
        if self.channels <= 2 {
            wanted.min(192)
        } else {
            wanted
        }
    }

    pub fn codec_name(&self) -> String {
        let name = match self.disc_codec {
            Some(c) => c.name().to_string(),
            None if self.codec.starts_with("pcm_") => "PCM".into(),
            None => self.codec.to_uppercase(),
        };
        let channels = match self.channels {
            0 => return name,
            1 => "mono",
            2 => "stereo",
            6 => "5.1",
            8 => "7.1",
            n => return format!("{name} {n} canali"),
        };
        format!("{name} {channels}")
    }
}

impl MkvSubtitle {
    pub fn codec_name(&self) -> &str {
        match (self.kind, self.codec.as_str()) {
            (SubtitleKind::Pgs, _) => "Sottotitoli PGS",
            (_, "subrip" | "srt") => "Testo SRT",
            (_, "ass" | "ssa") => "Testo ASS",
            (SubtitleKind::Text(_), _) => "Testo",
            (_, "dvd_subtitle") => "VobSub (DVD)",
            (_, other) => other,
        }
    }
}

// ---- Lavoro ----

/// Scelte dell'utente per creare il disco.
#[derive(Debug, Clone)]
pub struct MkvChoices {
    /// Numero di traccia e, se va convertita, velocità del Dolby Digital. L'ordine è
    /// quello del disco: la prima parte da sola.
    pub audio: Vec<(u16, Option<u32>)>,
    pub subtitles: Vec<u16>,
    /// Sottotitoli visibili da subito, se se ne vogliono.
    pub start_subtitle: Option<u16>,
    /// Il disco è abbastanza grande per il video com'è.
    pub fits: bool,
    /// Spazio che resta per il video, in kbit/s.
    pub available_kbps: u32,
    /// Ricodifica anche se si potrebbe copiare, per la massima compatibilità.
    pub force_reencode: bool,
    /// Codificatore su scheda video, altrimenti x264/x265.
    pub gpu: Option<Encoder>,
    pub two_pass: bool,
    pub quality: u8,
    pub resize_720: bool,
    pub output: Output,
    pub out_path: PathBuf,
    pub work_dir: PathBuf,
}

/// Peso stimato nel disco di una traccia copiata: pacchetti più piccoli hanno
/// più intestazioni, per questo l'audio cresce più del video.
pub fn disc_bytes(kind: MkvTrackType, file_bytes: u64) -> u64 {
    let overhead = match kind {
        MkvTrackType::Video => 1.05,
        _ => 1.12,
    };
    (file_bytes as f64 * overhead) as u64
}

/// Peso stimato di tabelle, indici e struttura del disco, misurato sulle ISO di prova.
pub fn structure_bytes(duration_secs: f64) -> u64 {
    (duration_secs * 150_000.0 / 8.0) as u64
}

/// Peso stimato di una traccia di testo disegnata come immagini PGS.
pub fn rendered_subtitle_bytes(duration_secs: f64) -> u64 {
    (duration_secs * 40_000.0 / 8.0) as u64
}

impl MkvInfo {
    pub fn open(path: &Path) -> Result<Self, String> {
        let tracks = bdr_formats::mkv::read_tracks(path).map_err(|e| e.to_string())?;
        let bytes = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let mut info = parse_probe(path, bytes, &run_ffprobe(&probe_args(path))?, &tracks)?;
        let index = info.index_of(info.video.number);
        let start = info.duration_secs * 0.3;
        info.video.keyframe_gap_secs = run_ffprobe(&keyframe_args(path, index, start))
            .ok()
            .and_then(|csv| parse_keyframe_gap(&csv));
        if info.video.hdr.is_some() {
            let args = hdr::ffprobe_stream_args(&path.to_string_lossy(), &index.to_string());
            if let Some(h) = run_ffprobe(&args).ok().and_then(|j| hdr::parse_ffprobe(&j)) {
                info.video.hdr = Some(h);
            }
        }
        Ok(info)
    }

    fn index_of(&self, number: u16) -> usize {
        self.indexes
            .iter()
            .find(|(n, _)| *n == number)
            .map_or(0, |(_, i)| *i)
    }

    fn start_of(&self, number: u16) -> Option<f64> {
        self.track_starts
            .iter()
            .find(|(n, _)| *n == number)
            .map(|(_, t)| *t)
    }

    /// Bitrate della ricodifica: riempire il disco non serve se il video di
    /// partenza ne ha molto meno.
    fn reencode_kbps(&self, video_bytes: u64, available: u32, hevc: bool) -> u32 {
        let original = video_bytes as f64 * 8.0 / self.duration_secs / 1000.0;
        let factor = match self.video.codec.as_str() {
            "hevc" | "av1" | "vp9" if !hevc => 2.0,
            _ => 1.3,
        };
        let (floor, cap) = if self.video.is_uhd() {
            (20_000.0, 80_000.0)
        } else {
            (8_000.0, 35_000.0)
        };
        ((original * factor).clamp(floor, cap) as u32).min(available)
    }

    /// Ricodifica prevista con queste scelte, o `None` se il video si copia.
    /// `video_bytes` è il peso del video nel file.
    pub fn plan_reencode(
        &self,
        c: &MkvChoices,
        video_bytes: u64,
    ) -> Option<(VideoTrack, Reencode)> {
        let v = &self.video;
        let forced = c.force_reencode || v.must_reencode();
        if c.fits && !forced {
            return None;
        }
        let t = v.target(forced, c.resize_720);
        let same_rate = standard_rate(v.fps) == Some(t.fps) && !v.variable_fps;
        // Il cambio di cadenza e di colori lo fa solo FFmpeg.
        let gpu = c.gpu.filter(|_| same_rate && !t.frame.to_bt709);
        let encoder = gpu.unwrap_or(if t.hevc { Encoder::X265 } else { Encoder::X264 });
        Some((
            VideoTrack {
                pid: v.number,
                codec: if t.hevc {
                    VideoCodec::Hevc
                } else {
                    VideoCodec::Avc
                },
                fps: Some(t.fps.into()),
                uhd: t.uhd,
            },
            Reencode {
                encoder,
                video_kbps: self.reencode_kbps(video_bytes, c.available_kbps, t.hevc),
                two_pass: c.two_pass,
                preset: X26X_PRESETS[usize::from(c.quality.min(4))].into(),
                hdr: v.hdr.clone(),
                resize_720: false,
                deinterlace: v.interlaced,
                quality: c.quality,
                frame: Some(t.frame),
            },
        ))
    }

    /// Prepara il lavoro che crea il disco.
    pub fn job(&self, c: &MkvChoices, video_bytes: u64) -> Result<JobSpec, String> {
        let issues = self.video.issues();
        if let Some(i) = issues.iter().find(|i| i.severity == Severity::Blocked) {
            return Err(i.text.clone());
        }
        let (video, reencode) = match self.plan_reencode(c, video_bytes) {
            Some((v, r)) => (v, Some(r)),
            None => (
                VideoTrack {
                    pid: self.video.number,
                    codec: self.video.disc_codec().ok_or("formato video non ammesso")?,
                    fps: standard_rate(self.video.fps).map(String::from),
                    uhd: self.video.is_uhd(),
                },
                None,
            ),
        };
        let (w, h) = match reencode.as_ref().and_then(|r| r.frame.as_ref()) {
            Some(f) => {
                let (w, h) = f.scale.unwrap_or((self.video.width, self.video.height));
                (w + f.pad[0] + f.pad[2], h + f.pad[1] + f.pad[3])
            }
            None => (self.video.width, self.video.height),
        };
        // Anche sui dischi 4K i sottotitoli sono immagini a 1080p.
        let graphics = if h >= 1080 { (1920, 1080) } else { (w, h) };
        let audio: Vec<AudioTrack> = c
            .audio
            .iter()
            .filter_map(|(number, kbps)| {
                let a = self.audio.iter().find(|a| a.number == *number)?;
                Some(AudioTrack {
                    pid: a.number,
                    codec: match a.disc_codec {
                        Some(Codec::Ac3) => AudioCodec::Ac3,
                        Some(Codec::Eac3) => AudioCodec::Eac3,
                        Some(Codec::TrueHd) => AudioCodec::TrueHd,
                        Some(Codec::Dts) => AudioCodec::Dts,
                        Some(Codec::DtsHdMa | Codec::DtsHdHra) => AudioCodec::DtsHd,
                        _ => AudioCodec::Other,
                    },
                    language: a.language.clone(),
                    convert_to_ac3_kbps: kbps.or(a.must_convert().then(|| a.ac3_kbps(640))),
                    channels: Some(a.channels),
                })
            })
            .collect();
        let subtitles: Vec<SubtitleTrack> = self
            .subtitles
            .iter()
            .filter(|s| c.subtitles.contains(&s.number))
            .filter_map(|s| {
                Some(SubtitleTrack {
                    pid: s.number,
                    language: s.language.clone(),
                    text: match s.kind {
                        SubtitleKind::Pgs => None,
                        SubtitleKind::Text(t) => Some(t),
                        SubtitleKind::Unsupported => return None,
                    },
                })
            })
            .collect();
        // FFmpeg fa partire tutto dall'inizio del file, tsMuxeR dal primo fotogramma.
        let zero = if reencode.is_some() {
            self.start_secs
        } else {
            self.start_of(video.pid).unwrap_or(self.start_secs)
        };
        let (mut shifts_ms, mut extract) = (Vec::new(), Vec::new());
        for a in audio.iter().filter(|a| a.convert_to_ac3_kbps.is_none()) {
            let delay = self.start_of(a.pid).unwrap_or(zero) - zero;
            if delay > 0.0 {
                shifts_ms.push((a.pid, (delay * 1000.0).round() as i64));
            } else if delay < -MAX_EARLY_SECS {
                extract.push(a.pid);
            }
        }
        // I sottotitoli PGS conservano i tempi del file.
        if zero > MAX_EARLY_SECS {
            extract.extend(subtitles.iter().filter(|t| t.text.is_none()).map(|t| t.pid));
        }
        Ok(JobSpec {
            segments: Vec::new(),
            playlist: None,
            mkv: Some(MkvSource {
                path: self.path.clone(),
                indexes: self.indexes.clone(),
                shifts_ms,
                extract,
                trim_secs: (zero - self.start_secs).max(0.0),
                graphics,
                hw_decode: self.video.disc_codec().is_some()
                    && (self.video.pix_fmt == "yuv420p"
                        || (self.video.codec == "hevc" && self.video.pix_fmt == "yuv420p10le")),
            }),
            duration_secs: self.duration_secs,
            chapters_secs: self.chapters_secs.clone(),
            video,
            extra_video_pids: Vec::new(),
            audio,
            subtitles,
            start_subtitle: c.start_subtitle,
            reencode,
            output: c.output,
            out_path: c.out_path.clone(),
            work_dir: c.work_dir.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video() -> MkvVideo {
        MkvVideo {
            number: 1,
            codec: "h264".into(),
            width: 1920,
            height: 1080,
            sar: 1.0,
            fps: 24000.0 / 1001.0,
            variable_fps: false,
            interlaced: false,
            pix_fmt: "yuv420p".into(),
            level: 41,
            hdr: None,
            dolby_vision_profile: None,
            keyframe_gap_secs: Some(1.0),
        }
    }

    fn worst(v: &MkvVideo) -> Option<Severity> {
        let i = v.issues();
        [Severity::Blocked, Severity::Reencode, Severity::Advice]
            .into_iter()
            .find(|s| i.iter().any(|x| x.severity == *s))
    }

    #[test]
    fn standard_video_is_copied_and_the_rest_is_reencoded() {
        assert_eq!(worst(&video()), None);
        let check = |f: fn(&mut MkvVideo), want| {
            let mut v = video();
            f(&mut v);
            assert_eq!(worst(&v), want, "{v:?}");
        };
        check(|v| v.height = 800, Some(Severity::Reencode));
        check(|v| v.level = 51, Some(Severity::Reencode));
        check(
            |v| v.pix_fmt = "yuv420p10le".into(),
            Some(Severity::Reencode),
        );
        check(|v| v.codec = "av1".into(), Some(Severity::Reencode));
        check(|v| v.fps = 50.0, Some(Severity::Reencode));
        check(|v| v.fps = 30.0, Some(Severity::Reencode));
        check(|v| v.fps = 25.0, Some(Severity::Advice));
        check(|v| v.keyframe_gap_secs = Some(10.0), Some(Severity::Advice));
        check(|v| v.codec = "hevc".into(), Some(Severity::Advice));
        check(
            |v| {
                v.fps = 25.0;
                v.interlaced = true;
            },
            None,
        );
        check(
            |v| {
                (v.width, v.height, v.level) = (3840, 2160, 153);
                v.codec = "hevc".into();
                v.pix_fmt = "yuv420p10le".into();
            },
            None,
        );
        check(
            |v| v.dolby_vision_profile = Some(5),
            Some(Severity::Blocked),
        );
    }

    #[test]
    fn frames_get_black_bars_without_distortion() {
        let frame = |w, h, sar, tw, th| {
            let mut v = video();
            (v.width, v.height, v.sar) = (w, h, sar);
            v.fit_frame(tw, th)
        };
        let f = frame(1920, 800, 1.0, 1920, 1080);
        assert_eq!((f.scale, f.pad), (None, [0, 140, 0, 140]));
        // Quasi giusto: solo bande, niente ridimensionamento.
        let f = frame(1916, 1036, 1.0, 1920, 1080);
        assert_eq!((f.scale, f.pad), (None, [2, 22, 2, 22]));
        // DVD PAL 16:9 anamorfico.
        let f = frame(720, 576, 64.0 / 45.0, 1920, 1080);
        assert_eq!((f.scale, f.pad), (Some((1920, 1080)), [0; 4]));
        assert!(f.to_bt709);
        let f = frame(4096, 2160, 1.0, 3840, 2160);
        assert_eq!((f.scale, f.pad), (Some((3840, 2026)), [0, 66, 0, 68]));
    }

    #[test]
    fn output_format_and_rate() {
        let mut v = video();
        v.codec = "hevc".into();
        // Per la compatibilità si passa a H.264, per lo spazio si resta in H.265.
        assert!(!v.target(true, false).hevc);
        assert!(v.target(false, false).hevc);
        v.fps = 60000.0 / 1001.0;
        assert_eq!(v.target(true, false).fps, "29.97");
        v.fps = 50.0;
        assert_eq!(v.target(true, false).fps, "25");
        (v.width, v.height) = (1280, 536);
        let t = v.target(true, false);
        assert_eq!((t.fps, t.frame.pad), ("50", [0, 92, 0, 92]));
        v.fps = 25.0;
        let t = v.target(true, false);
        assert_eq!((t.fps, t.frame.scale), ("25", Some((1920, 804))));
        assert_eq!(uhd_rate(29.97), "50");
    }

    #[test]
    fn keyframe_gap() {
        assert_eq!(
            parse_keyframe_gap("10.0,K__\n10.5,___\n12.0,K__\n12.5,__\n"),
            Some(2.0)
        );
        assert_eq!(parse_keyframe_gap("10.0,K__\n39.0,___\n"), Some(29.0));
        assert_eq!(parse_keyframe_gap(""), None);
    }

    const PROBE: &str = r#"{"streams":[
        {"index":0,"codec_name":"h264","codec_type":"video","width":1920,"height":1080,
         "pix_fmt":"yuv420p","level":41,"field_order":"progressive","sample_aspect_ratio":"1:1",
         "r_frame_rate":"24000/1001","avg_frame_rate":"24000/1001",
         "tags":{"NUMBER_OF_BYTES-eng":"9000"}},
        {"index":1,"codec_name":"aac","codec_type":"audio","sample_rate":"44100","channels":2,
         "tags":{"language":"ita","NUMBER_OF_BYTES-eng":"900"}},
        {"index":2,"codec_name":"dts","profile":"DTS-HD MA","codec_type":"audio","sample_rate":"48000",
         "start_time":"1.500000","channels":6,"tags":{"language":"eng","NUMBER_OF_BYTES-eng":"100"}},
        {"index":3,"codec_name":"ass","codec_type":"subtitle","disposition":{"forced":1},
         "tags":{"language":"und","NUMBER_OF_BYTES-eng":"0"}},
        {"index":4,"codec_name":"mjpeg","codec_type":"video","width":1,"height":1,
         "disposition":{"attached_pic":1}}],
        "chapters":[],"format":{"duration":"1300.0"}}"#;

    fn tracks(numbers: [u64; 4]) -> Vec<MkvTrack> {
        use MkvTrackType::*;
        numbers
            .into_iter()
            .zip([Video, Audio, Audio, Subtitle])
            .map(|(number, kind)| MkvTrack { number, kind })
            .collect()
    }

    #[test]
    fn job_uses_track_numbers_for_tsmuxer_and_indexes_for_ffmpeg() {
        let path = Path::new("/v/film.mkv");
        let info = parse_probe(path, 10_050, PROBE, &tracks([1, 4, 9, 12])).unwrap();
        assert_eq!(info.sizes.as_ref().unwrap()[&4], 900);
        assert_eq!(info.chapters_secs, [0.0, 600.0, 1200.0]);
        assert_eq!(info.audio[1].disc_codec, Some(Codec::DtsHdMa));
        assert!(info.audio[0].must_convert() && !info.audio[1].must_convert());
        assert_eq!(info.subtitles[0].language, None);

        let mut c = MkvChoices {
            audio: vec![(4, None), (9, None)],
            subtitles: vec![12],
            start_subtitle: None,
            fits: true,
            available_kbps: 30_000,
            force_reencode: false,
            gpu: None,
            two_pass: true,
            quality: 3,
            resize_720: false,
            output: Output::Iso,
            out_path: "/v/film.iso".into(),
            work_dir: "/v/tmp".into(),
        };
        let spec = info.job(&c, 9000).unwrap();
        let steps = crate::build_steps(&spec).unwrap();
        // Il file si legge una volta sola per convertire audio e sottotitoli.
        assert_eq!(steps.len(), 2);
        let a = steps[0].args.join(" ");
        assert!(a.contains("-i /v/film.mkv") && !a.contains("concat"), "{a}");
        assert!(a.contains("-map 0:1") && a.contains("-map 0:3"), "{a}");
        assert!(a.contains("-ar 48000") && a.contains("-ac 2"), "{a}");
        let meta = crate::tsmuxer_meta(&spec);
        assert!(
            meta.contains("V_MPEG4/ISO/AVC, \"/v/film.mkv\", track=1"),
            "{meta}"
        );
        assert!(
            meta.contains("A_DTS, \"/v/film.mkv\", track=9, lang=eng, timeshift=1500ms\n"),
            "{meta}"
        );
        assert!(meta.contains("S_TEXT/UTF8, "), "{meta}");
        assert!(
            !meta.contains("track=4") && !meta.contains("track=12"),
            "{meta}"
        );

        c.force_reencode = true;
        let steps = crate::build_steps(&info.job(&c, 9000).unwrap()).unwrap();
        assert_eq!(steps.len(), 4);
        assert!(steps[0].args.contains(&"8000k".to_string()));

        // Le statistiche che non tornano con il file non si usano.
        let old = parse_probe(path, 50_000, PROBE, &tracks([1, 4, 9, 12])).unwrap();
        assert_eq!(old.sizes, None);
        assert!(parse_probe(path, 1, PROBE, &tracks([1, 4, 9, 12])[..3]).is_err());
    }
}
