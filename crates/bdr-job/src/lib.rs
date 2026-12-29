//! Lavori di bdking: dalla scelta delle tracce ai comandi da eseguire.
//!
//! Due strade:
//! - **copia diretta** (remux): le tracce tenute vengono rimesse in una nuova
//!   struttura Blu-ray con tsMuxeR, senza perdita di qualità;
//! - **ricodifica**: il video viene ricodificato con x265 (UHD, HDR10) o x264
//!   (1080p) tramite FFmpeg al bitrate calcolato, poi rimesso insieme alle
//!   tracce audio e sottotitoli.
//!
//! Le opzioni degli encoder sono un punto di partenza: la fase 0 del piano le
//! confronterà con quelle usate da BD-Rebuilder.

pub mod full_disc;
pub mod hdr;
pub mod mkv;
pub mod runner;
pub mod startup;
pub mod truehd;

use std::path::{Path, PathBuf};

use bdr_tools::Tool;
use serde::{Deserialize, Serialize};
use startup::{StartSubtitles, StartupFix};
use truehd::TrueHdJoin;

pub use hdr::HdrMeta;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    Avc,
    Hevc,
    Vc1,
    Mpeg2,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoTrack {
    pub pid: u16,
    pub codec: VideoCodec,
    /// Ad esempio "23.976"; serve a tsMuxeR per gli stream elementari.
    pub fps: Option<String>,
    pub uhd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioCodec {
    Ac3,
    Eac3,
    TrueHd,
    Dts,
    DtsHd,
    Lpcm,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrack {
    pub pid: u16,
    pub codec: AudioCodec,
    pub language: Option<String>,
    /// Se impostato, converte in Dolby Digital a questo bitrate (kbit/s).
    pub convert_to_ac3_kbps: Option<u32>,
    /// Canali della traccia di partenza, se si sanno.
    #[serde(default)]
    pub channels: Option<u32>,
}

impl AudioTrack {
    /// Canali del Dolby Digital: sotto i 256 kbps, o se la sorgente è stereo o
    /// mono, si fa in stereo.
    fn ac3_channels(&self, kbps: u32) -> &'static str {
        if kbps < 256 || self.channels.is_some_and(|c| (1..=2).contains(&c)) {
            "2"
        } else {
            "6"
        }
    }
}

/// Sottotitoli di testo, che tsMuxeR disegna come immagini.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSubtitle {
    /// Già in formato SRT.
    Srt,
    /// Altro formato (ASS, WebVTT...): si tiene il testo, senza stili.
    Styled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub pid: u16,
    pub language: Option<String>,
    /// Presente se sono testo e non immagini PGS.
    #[serde(default)]
    pub text: Option<TextSubtitle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoder {
    X265,
    X264,
    /// NVEncC (schede NVIDIA).
    NvEnc,
    /// QSVEncC (grafica Intel).
    QsvEnc,
    /// VCEEncC (schede AMD).
    VceEnc,
}

impl Encoder {
    pub fn is_gpu(self) -> bool {
        matches!(self, Encoder::NvEnc | Encoder::QsvEnc | Encoder::VceEnc)
    }

    pub fn tool(self) -> Tool {
        match self {
            Encoder::X265 | Encoder::X264 => Tool::Ffmpeg,
            Encoder::NvEnc => Tool::NvEncC,
            Encoder::QsvEnc => Tool::QsvEncC,
            Encoder::VceEnc => Tool::VceEncC,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Encoder::X265 => "x265",
            Encoder::X264 => "x264",
            Encoder::NvEnc => "NVEnc (NVIDIA)",
            Encoder::QsvEnc => "QSVEnc (Intel)",
            Encoder::VceEnc => "VCEEnc (AMD)",
        }
    }
}

/// `true` se il video ricodificato è HEVC (H.265), `false` se è H.264.
/// Con le schede video si resta in HEVC per i dischi UHD e le sorgenti HEVC.
pub fn output_is_hevc(r: &Reencode, video: &VideoTrack) -> bool {
    match r.encoder {
        Encoder::X265 => true,
        Encoder::X264 => false,
        _ => video.uhd || video.codec == VideoCodec::Hevc,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reencode {
    pub encoder: Encoder,
    pub video_kbps: u32,
    pub two_pass: bool,
    /// Preset di x264/x265: "medium", "slow", "slower"...
    pub preset: String,
    pub hdr: Option<HdrMeta>,
    /// Riduce un 1080p a 1280x720.
    #[serde(default)]
    pub resize_720: bool,
    /// Applica il deinterlacciamento (sorgenti 1080i).
    #[serde(default)]
    pub deinterlace: bool,
    /// Livello di qualità per gli encoder su scheda video, da 0 (più veloce)
    /// a 4 (più lento e migliore). Per x264/x265 vale `preset`.
    #[serde(default = "default_quality")]
    pub quality: u8,
    /// Porta il video a una misura standard.
    #[serde(default)]
    pub frame: Option<Frame>,
}

/// Come mettere il video in un fotogramma da Blu-ray.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Misura a cui ridimensionare prima di aggiungere le bande.
    pub scale: Option<(u32, u32)>,
    /// Bande nere: sinistra, sopra, destra, sotto.
    pub pad: [u32; 4],
    /// Converte i colori della definizione standard in quelli dell'HD.
    pub to_bt709: bool,
}

impl Frame {
    fn ffmpeg_filters(&self) -> Vec<String> {
        let mut f = Vec::new();
        if let Some((w, h)) = self.scale {
            let colors = if self.to_bt709 {
                ":out_color_matrix=bt709"
            } else {
                ""
            };
            f.push(format!("scale={w}:{h}:flags=lanczos{colors}"));
        }
        let [l, t, r, b] = self.pad;
        if self.pad != [0; 4] {
            f.push(format!("pad=iw+{}:ih+{}:{l}:{t}", l + r, t + b));
        }
        if !f.is_empty() {
            f.push(s("setsar=1"));
        }
        f
    }
}

fn default_quality() -> u8 {
    3
}

/// Preset di x264/x265 per i cinque livelli di qualità.
pub const X26X_PRESETS: [&str; 5] = ["veryfast", "faster", "fast", "slow", "slower"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Output {
    /// Cartella con `BDMV/` e `CERTIFICATE/`, pronta da masterizzare.
    BdmvFolder,
    /// Immagine ISO masterizzabile (scritta direttamente da tsMuxeR).
    Iso,
    /// File Matroska unico.
    Mkv,
}

/// Pezzo di un file `.m2ts` usato dalla playlist, con inizio e fine in secondi
/// sull'orologio del file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub path: PathBuf,
    pub in_secs: f64,
    pub out_secs: f64,
    /// Inizio e fine del clip intero (dal CLPI): servono a capire se il pezzo
    /// usa tutto il file o solo una parte.
    #[serde(default)]
    pub clip_start_secs: Option<f64>,
    #[serde(default)]
    pub clip_end_secs: Option<f64>,
}

impl Segment {
    /// `true` se il pezzo usa il clip dall'inizio alla fine (entro mezzo fotogramma).
    pub fn is_whole_clip(&self) -> bool {
        match (self.clip_start_secs, self.clip_end_secs) {
            (Some(a), Some(b)) => {
                (self.in_secs - a).abs() < 0.02 && (self.out_secs - b).abs() < 0.02
            }
            _ => true,
        }
    }
}

/// File MKV di partenza. Nel lavoro i `pid` sono i numeri di traccia del file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MkvSource {
    pub path: PathBuf,
    /// Numero di traccia (usato da tsMuxeR) e indice del flusso (usato da FFmpeg).
    pub indexes: Vec<(u16, usize)>,
    /// Ritardo in millisecondi delle tracce che cominciano dopo il video: tsMuxeR
    /// le farebbe partire insieme.
    pub shifts_ms: Vec<(u16, i64)>,
    /// Tracce da copiare ma che cominciano prima del video: tsMuxeR non sa
    /// anticiparle, quindi le taglia FFmpeg.
    pub extract: Vec<u16>,
    /// Secondi da togliere all'inizio delle tracce scritte da FFmpeg.
    pub trim_secs: f64,
    /// Misura delle immagini in cui disegnare i sottotitoli di testo.
    pub graphics: (u32, u32),
    /// Il formato è tra quelli che le schede video sanno decodificare.
    pub hw_decode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSpec {
    /// Se presente si parte da questo file e non da `segments` e `playlist`.
    #[serde(default)]
    pub mkv: Option<MkvSource>,
    /// Pezzi del titolo, nell'ordine di riproduzione.
    pub segments: Vec<Segment>,
    /// Playlist `.mpls` del titolo: tsMuxeR la legge direttamente e rispetta
    /// ordine e tagli dei clip.
    pub playlist: Option<PathBuf>,
    pub duration_secs: f64,
    pub chapters_secs: Vec<f64>,
    pub video: VideoTrack,
    /// Altri flussi video da tenere nella copia diretta (es. layer Dolby Vision).
    pub extra_video_pids: Vec<u16>,
    /// La prima è quella che parte da sola.
    pub audio: Vec<AudioTrack>,
    pub subtitles: Vec<SubtitleTrack>,
    /// Sottotitoli visibili da subito, tra quelli in `subtitles`.
    pub start_subtitle: Option<u16>,
    pub reencode: Option<Reencode>,
    pub output: Output,
    /// Cartella di destinazione, oppure file `.iso`/`.mkv`.
    pub out_path: PathBuf,
    /// Cartella per i file temporanei.
    pub work_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ProgressKind {
    /// FFmpeg con `-progress pipe:1`: avanzamento dai tempi `out_time_us`.
    Ffmpeg {
        duration_secs: f64,
    },
    /// tsMuxeR stampa righe come `42.1% complete`.
    TsMuxer,
    /// Gli encoder di rigaya (NVEncC, QSVEncC, VCEEncC) stampano righe come
    /// `[42.1%] 1234 frames: ...`, oppure solo `1234 frames: ...` quando non
    /// conoscono la durata (come con l'elenco ffconcat): allora l'avanzamento
    /// si calcola sui fotogrammi attesi.
    Frames {
        total_frames: u64,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    pub label: String,
    pub tool: Tool,
    pub args: Vec<String>,
    pub progress: ProgressKind,
    /// Peso relativo nella barra di avanzamento complessiva.
    pub weight: f64,
    /// File da scrivere prima di eseguire il passo (es. il `.meta` di tsMuxeR).
    pub write_files: Vec<(PathBuf, String)>,
    /// Correzione da fare al disco quando il programma ha finito.
    pub startup: Option<StartupFix>,
    /// Tracce TrueHD da completare alla fine del passo.
    pub joins: Vec<TrueHdJoin>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BuildError {
    #[error("nessun file sorgente")]
    NoFiles,
    #[error("la ricodifica di questo formato video non è ancora supportata per l'uscita MKV")]
    Unsupported,
}

fn s(x: impl Into<String>) -> String {
    x.into()
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Elenco per il demuxer `concat` di FFmpeg: ogni pezzo con inizio e fine,
/// così FFmpeg legge esattamente quello che riproduce la playlist.
///
/// Il demuxer `concat` non conserva i PID: per questo dichiariamo i flussi con
/// `exact_stream_id`, e nell'uscita il flusso `n` è il PID `pids[n]`.
pub fn ffconcat(segments: &[Segment], pids: &[u16]) -> String {
    let mut out = s("ffconcat version 1.0\n");
    for pid in pids {
        out.push_str(&format!("stream\nexact_stream_id {pid:#x}\n"));
    }
    for seg in segments {
        let p = path_str(&seg.path).replace('\'', "'\\''");
        out.push_str(&format!(
            "file '{p}'\ninpoint {:.6}\noutpoint {:.6}\n",
            seg.in_secs, seg.out_secs
        ));
    }
    out
}

pub fn ffconcat_path(spec: &JobSpec) -> PathBuf {
    spec.work_dir.join("titolo.ffconcat")
}

/// `true` se tsMuxeR non può leggere il titolo direttamente dalla playlist.
///
/// tsMuxeR legge dalla playlist solo l'elenco dei file e copia ogni clip per
/// intero, ignorando inizio e fine dei pezzi (verificato con tsMuxeR 2.7).
/// Se un pezzo usa solo una parte del clip, o lo stesso clip torna più volte,
/// bdking taglia prima ogni pezzo con tsMuxeR e poi li unisce.
pub fn needs_cutting(spec: &JobSpec) -> bool {
    if spec.playlist.is_none() {
        return false;
    }
    let partial = spec.segments.iter().any(|g| !g.is_whole_clip());
    let repeated = spec
        .segments
        .iter()
        .enumerate()
        .any(|(i, g)| spec.segments[..i].iter().any(|h| h.path == g.path));
    partial || repeated
}

pub fn piece_path(spec: &JobSpec, i: usize) -> PathBuf {
    spec.work_dir.join(format!("pezzo_{i:03}.m2ts"))
}

/// Da dove tsMuxeR legge le tracce del titolo, e con quali PID.
pub struct Source {
    /// Elenco dei file per il `.meta`, già tra virgolette e uniti con `+`.
    pub files: String,
    /// PID originale -> PID nei file da leggere.
    pids: Vec<(u16, u16)>,
}

impl Source {
    pub fn pid(&self, original: u16) -> u16 {
        self.pids
            .iter()
            .find(|(o, _)| *o == original)
            .map(|(_, n)| *n)
            .unwrap_or(original)
    }
}

/// Tracce copiate in ogni pezzo tagliato, nell'ordine del `.meta`, con i PID che
/// tsMuxeR assegna: video 0x1011 e seguenti, audio 0x1100 e seguenti,
/// sottotitoli 0x1200 e seguenti.
fn piece_tracks(spec: &JobSpec) -> Vec<(String, u16, u16)> {
    let mut v = Vec::new();
    let vcodec = tsmuxer_codec_video(spec.video.codec);
    v.push((s(vcodec), spec.video.pid, 0x1011));
    for (j, pid) in spec.extra_video_pids.iter().enumerate() {
        v.push((s(vcodec), *pid, 0x1012 + j as u16));
    }
    for (k, a) in spec.audio.iter().enumerate() {
        v.push((s(tsmuxer_codec_audio(a.codec)), a.pid, 0x1100 + k as u16));
    }
    for (k, t) in spec.subtitles.iter().enumerate() {
        v.push((s("S_HDMV/PGS"), t.pid, 0x1200 + k as u16));
    }
    v
}

pub fn source(spec: &JobSpec) -> Source {
    if needs_cutting(spec) {
        let files = (0..spec.segments.len())
            .map(|i| format!("\"{}\"", path_str(&piece_path(spec, i))))
            .collect::<Vec<_>>()
            .join("+");
        let pids = piece_tracks(spec)
            .into_iter()
            .map(|(_, o, n)| (o, n))
            .collect();
        return Source { files, pids };
    }
    let files = match (&spec.mkv, &spec.playlist) {
        (Some(m), _) => format!("\"{}\"", path_str(&m.path)),
        (None, Some(pl)) => format!("\"{}\"", path_str(pl)),
        (None, None) => spec
            .segments
            .iter()
            .map(|f| format!("\"{}\"", path_str(&f.path)))
            .collect::<Vec<_>>()
            .join("+"),
    };
    Source {
        files,
        pids: Vec::new(),
    }
}

/// `.meta` che taglia un pezzo dal suo clip.
pub fn piece_meta(spec: &JobSpec, i: usize) -> String {
    let g = &spec.segments[i];
    let mut opt = s("MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500");
    if !g.is_whole_clip() {
        let start = g.clip_start_secs.unwrap_or(g.in_secs);
        let ms = |t: f64| ((t - start) * 1000.0).round().max(0.0) as u64;
        opt.push_str(&format!(
            " --cut-start={}ms --cut-end={}ms",
            ms(g.in_secs),
            ms(g.out_secs)
        ));
    }
    let mut lines = vec![opt];
    let file = path_str(&g.path);
    for (codec, pid, _) in piece_tracks(spec) {
        lines.push(format!("{codec}, \"{file}\", track={pid}"));
    }
    lines.join("\n") + "\n"
}

/// `true` se il lavoro passa da un file intermedio creato da tsMuxeR.
///
/// Per ricodificare il video o convertire l'audio di un disco, tsMuxeR legge
/// prima la playlist e scrive in un unico `.m2ts` il video e le tracce audio
/// da convertire, con gli stessi tagli della copia diretta. Leggere i pezzi
/// con l'elenco `ffconcat` faceva rientrare all'inizio di un pezzo i
/// fotogrammi tra il fotogramma chiave precedente e il punto d'inizio, e il
/// video si spostava rispetto all'audio.
pub fn uses_intermediate(spec: &JobSpec) -> bool {
    spec.playlist.is_some()
        && spec.output != Output::Mkv
        && (spec.reencode.is_some() || spec.audio.iter().any(|a| a.convert_to_ac3_kbps.is_some()))
}

pub fn intermediate_path(spec: &JobSpec) -> PathBuf {
    spec.work_dir.join("titolo.m2ts")
}

/// Tracce audio copiate nel file intermedio: quelle da convertire.
fn intermediate_audio(spec: &JobSpec) -> impl Iterator<Item = &AudioTrack> {
    spec.audio
        .iter()
        .filter(|a| a.convert_to_ac3_kbps.is_some())
}

/// Contenuto del `.meta` per il file intermedio.
pub fn intermediate_meta(spec: &JobSpec) -> String {
    let source = source(spec);
    let src = &source.files;
    let mut lines = vec![s(
        "MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500",
    )];
    lines.push(format!(
        "{}, {src}, track={}",
        tsmuxer_codec_video(spec.video.codec),
        source.pid(spec.video.pid)
    ));
    for a in intermediate_audio(spec) {
        lines.push(format!(
            "{}, {src}, track={}",
            tsmuxer_codec_audio(a.codec),
            source.pid(a.pid)
        ));
    }
    lines.join("\n") + "\n"
}

fn ffmpeg_common(spec: &JobSpec) -> Vec<String> {
    let mut a = vec![
        s("-hide_banner"),
        s("-nostats"),
        s("-y"),
        s("-progress"),
        s("pipe:1"),
    ];
    if let Some(m) = &spec.mkv {
        a.extend([s("-i"), path_str(&m.path)]);
    } else if uses_intermediate(spec) {
        a.extend([s("-i"), path_str(&intermediate_path(spec))]);
    } else {
        a.extend([
            s("-f"),
            s("concat"),
            s("-safe"),
            s("0"),
            s("-i"),
            path_str(&ffconcat_path(spec)),
        ]);
    }
    a
}

/// Frequenza esatta per FFmpeg ("23.976" diventa "24000/1001").
pub fn exact_rate(fps: Option<&str>) -> String {
    match fps {
        Some("23.976") => s("24000/1001"),
        Some("29.97") => s("30000/1001"),
        Some("59.94") => s("60000/1001"),
        Some(f) => s(f),
        None => s("24000/1001"),
    }
}

/// PID dichiarati nell'elenco `ffconcat`, in quest'ordine.
pub fn concat_pids(spec: &JobSpec) -> Vec<u16> {
    let mut v = vec![spec.video.pid];
    v.extend(spec.audio.iter().map(|a| a.pid));
    v.extend(spec.subtitles.iter().map(|t| t.pid));
    v
}

/// Flusso FFmpeg che corrisponde a un PID.
fn pid_map(spec: &JobSpec, pid: u16) -> String {
    if let Some(m) = &spec.mkv {
        let i = m.indexes.iter().find(|(n, _)| *n == pid);
        return format!("0:{}", i.map_or(0, |(_, i)| *i));
    }
    if uses_intermediate(spec) {
        if pid == spec.video.pid {
            return s("0:v:0");
        }
        let k = intermediate_audio(spec)
            .position(|a| a.pid == pid)
            .unwrap_or(0);
        return format!("0:a:{k}");
    }
    let i = concat_pids(spec)
        .iter()
        .position(|p| *p == pid)
        .unwrap_or(0);
    format!("0:{i}")
}

pub fn video_es_path(spec: &JobSpec) -> PathBuf {
    let ext = match &spec.reencode {
        Some(r) if !output_is_hevc(r, &spec.video) => "264",
        _ => "hevc",
    };
    spec.work_dir.join(format!("video.{ext}"))
}

pub fn audio_es_path(spec: &JobSpec, pid: u16) -> PathBuf {
    spec.work_dir.join(format!("audio_{pid:04x}.ac3"))
}

pub fn subtitle_path(spec: &JobSpec, pid: u16) -> PathBuf {
    spec.work_dir.join(format!("sottotitoli_{pid:04x}.srt"))
}

/// Tracce TrueHD di un MKV copiate nel disco: vanno unite a una versione Dolby Digital.
fn truehd_join(spec: &JobSpec, a: &AudioTrack) -> Option<TrueHdJoin> {
    if spec.mkv.is_none() || a.codec != AudioCodec::TrueHd || a.convert_to_ac3_kbps.is_some() {
        return None;
    }
    let file = |ext: &str| spec.work_dir.join(format!("truehd_{:04x}.{ext}", a.pid));
    Some(TrueHdJoin {
        truehd: file("thd"),
        core: file("core.ac3"),
        core_kbps: truehd::core_kbps(a.channels.unwrap_or(6)),
        out: file("ac3"),
    })
}

/// File in cui FFmpeg copia una traccia dell'MKV tagliandone l'inizio, con il
/// nome del formato, oppure `None` se tsMuxeR la legge direttamente.
fn extracted_path(spec: &JobSpec, pid: u16) -> Option<(PathBuf, &'static str)> {
    if !spec.mkv.as_ref()?.extract.contains(&pid) {
        return None;
    }
    let (ext, format) = match spec.audio.iter().find(|a| a.pid == pid).map(|a| a.codec) {
        Some(AudioCodec::Eac3) => ("ec3", "eac3"),
        Some(AudioCodec::TrueHd) => ("thd", "truehd"),
        Some(AudioCodec::Dts | AudioCodec::DtsHd) => ("dts", "dts"),
        Some(_) => ("ac3", "ac3"),
        None => ("sup", "sup"),
    };
    let name = format!("traccia_{pid:04x}.{ext}");
    Some((spec.work_dir.join(name), format))
}

/// Opzioni dell'encoder per un flusso conforme allo standard Blu-ray.
pub fn encoder_params(
    r: &Reencode,
    video: &VideoTrack,
    pass: Option<(u8, &Path)>,
) -> (String, String) {
    let fps = video
        .fps
        .as_deref()
        .and_then(|f| f.parse::<f64>().ok())
        .unwrap_or(24.0);
    let keyint = fps.round() as u32;
    let mut p: Vec<String> = Vec::new();
    match r.encoder {
        Encoder::X265 | Encoder::NvEnc | Encoder::QsvEnc | Encoder::VceEnc => {
            if video.uhd {
                p.push(s("uhd-bd=1"));
            }
            p.extend([
                format!("keyint={keyint}"),
                s("min-keyint=1"),
                format!(
                    "vbv-maxrate={}",
                    (r.video_kbps * 2).clamp(r.video_kbps, 100_000)
                ),
                format!("vbv-bufsize={}", 75_000.min(r.video_kbps * 2)),
                s("repeat-headers=1"),
                s("aud=1"),
                s("hrd=1"),
            ]);
            if let Some(h) = &r.hdr {
                p.extend([
                    s("hdr10=1"),
                    s("hdr10-opt=1"),
                    s("colorprim=bt2020"),
                    s("transfer=smpte2084"),
                    s("colormatrix=bt2020nc"),
                ]);
                if let Some(md) = &h.master_display {
                    p.push(format!("master-display={md}"));
                }
                if let Some(cll) = &h.max_cll {
                    p.push(format!("max-cll={cll}"));
                }
            }
        }
        Encoder::X264 => {
            p.extend([
                s("bluray-compat=1"),
                s("level=4.1"),
                format!("keyint={keyint}"),
                s("open-gop=1"),
                s("slices=4"),
                s("b-pyramid=strict"),
                s("nal-hrd=vbr"),
                s("aud=1"),
                format!("vbv-maxrate={}", 40_000.min(r.video_kbps * 2)),
                s("vbv-bufsize=30000"),
                s("colorprim=bt709"),
                s("transfer=bt709"),
                s("colormatrix=bt709"),
            ]);
            if r.frame.is_some() {
                // 4 fotogrammi di riferimento: il massimo a 1080p nel livello 4.1.
                p.push(s("ref=4"));
                // A 25 e 29,97 il Blu-ray prevede solo l'interlacciato: il video resta
                // progressivo ma viene dichiarato così.
                if matches!(video.fps.as_deref(), Some("25" | "29.97")) {
                    p.push(s("fake-interlaced=1"));
                }
            }
        }
    }
    if let Some((n, stats)) = pass {
        p.push(format!("pass={n}"));
        p.push(format!("stats={}", path_str(stats).replace(':', "\\:")));
    }
    let key = match r.encoder {
        Encoder::X264 => "-x264-params",
        _ => "-x265-params",
    };
    (s(key), p.join(":"))
}

/// Fotogrammi attesi del titolo, per l'avanzamento degli encoder su scheda video.
pub fn expected_frames(spec: &JobSpec) -> u64 {
    let fps = match spec.video.fps.as_deref() {
        Some("23.976") => 24000.0 / 1001.0,
        Some("29.97") => 30000.0 / 1001.0,
        Some("59.94") => 60000.0 / 1001.0,
        Some(f) => f.parse::<f64>().unwrap_or(24000.0 / 1001.0),
        None => 24000.0 / 1001.0,
    };
    (spec.duration_secs * fps).round() as u64
}

/// Comando per NVEncC, QSVEncC o VCEEncC: leggono l'elenco `ffconcat` con
/// libavformat e scrivono il video grezzo per tsMuxeR.
pub fn gpu_encoder_args(spec: &JobSpec, r: &Reencode) -> Vec<String> {
    let hevc = output_is_hevc(r, &spec.video);
    let q = usize::from(r.quality.min(4));
    let fps = spec
        .video
        .fps
        .as_deref()
        .and_then(|f| f.parse::<f64>().ok())
        .unwrap_or(24.0);
    let max_kbps = if hevc {
        (r.video_kbps * 2).clamp(r.video_kbps, 100_000)
    } else {
        40_000.min(r.video_kbps * 2).max(r.video_kbps)
    };
    // NVEnc decodifica sulla scheda (NVDEC): un 4K HEVC 10 bit sul processore
    // rallenta molto. Gli altri leggono con il decoder software.
    // Da un MKV può arrivare un formato che la scheda non decodifica.
    let decodable = spec.mkv.as_ref().is_none_or(|m| m.hw_decode);
    let reader = if r.encoder == Encoder::NvEnc && decodable {
        "--avhw"
    } else {
        "--avsw"
    };
    let mut a = vec![s(reader)];
    if let Some(m) = &spec.mkv {
        a.extend([s("-i"), path_str(&m.path)]);
    } else if uses_intermediate(spec) {
        a.extend([s("-i"), path_str(&intermediate_path(spec))]);
    } else {
        a.extend([
            s("--input-format"),
            s("concat"),
            s("--input-option"),
            s("safe:0"),
            s("-i"),
            path_str(&ffconcat_path(spec)),
        ]);
    }
    a.extend([
        s("--avsync"),
        s("forcecfr"),
        s("-c"),
        s(if hevc { "hevc" } else { "h264" }),
        s("--vbr"),
        r.video_kbps.to_string(),
        s("--max-bitrate"),
        max_kbps.to_string(),
        s("--vbv-bufsize"),
        (if hevc { 75_000 } else { 30_000 }).to_string(),
        s("--gop-len"),
        (fps.round() as u32).to_string(),
        s("--aud"),
        s("--repeat-headers"),
        s("--pic-struct"),
    ]);
    match r.encoder {
        Encoder::NvEnc => {
            let p = ["P4", "P5", "P6", "P7", "P7"][q];
            a.extend([s("--preset"), s(p)]);
            if q == 4 {
                a.extend([s("--lookahead"), s("32")]);
            }
            if r.two_pass {
                a.extend([s("--multipass"), s("2pass-full")]);
            }
        }
        Encoder::QsvEnc => {
            let p = ["fast", "balanced", "high", "higher", "best"][q];
            a.extend([s("--quality"), s(p)]);
        }
        Encoder::VceEnc => {
            let p = ["fast", "balanced", "balanced", "slow", "slower"][q];
            a.extend([s("--preset"), s(p)]);
        }
        _ => {}
    }
    if hevc {
        if spec.video.uhd {
            a.extend([s("--level"), s("5.1"), s("--tier"), s("high")]);
        } else {
            a.extend([s("--level"), s("4.1")]);
        }
        if r.hdr.is_some() || spec.video.uhd {
            a.extend([s("--output-depth"), s("10")]);
        }
        if r.hdr.is_some() {
            a.extend([
                s("--colorprim"),
                s("bt2020"),
                s("--transfer"),
                s("smpte2084"),
                s("--colormatrix"),
                s("bt2020nc"),
                s("--master-display"),
                s("copy"),
                s("--max-cll"),
                s("copy"),
            ]);
        }
    } else {
        a.extend([
            s("--level"),
            s("4.1"),
            s("--colorprim"),
            s("bt709"),
            s("--transfer"),
            s("bt709"),
            s("--colormatrix"),
            s("bt709"),
        ]);
    }
    if r.deinterlace {
        a.push(s("--vpp-yadif"));
    }
    if r.resize_720 && !spec.video.uhd {
        a.extend([s("--output-res"), s("1280x720")]);
    }
    if let Some(f) = &r.frame {
        if let Some((w, h)) = f.scale {
            a.extend([s("--output-res"), format!("{w}x{h}")]);
        }
        if f.pad != [0; 4] {
            a.extend([s("--vpp-pad"), f.pad.map(|p| p.to_string()).join(",")]);
        }
    }
    a.extend([s("-f"), s("raw"), s("-o"), path_str(&video_es_path(spec))]);
    a
}

fn tsmuxer_codec_video(c: VideoCodec) -> &'static str {
    match c {
        VideoCodec::Avc => "V_MPEG4/ISO/AVC",
        VideoCodec::Hevc => "V_MPEGH/ISO/HEVC",
        VideoCodec::Vc1 => "V_MS/VFW/WVC1",
        VideoCodec::Mpeg2 => "V_MPEG-2",
    }
}

fn tsmuxer_codec_audio(c: AudioCodec) -> &'static str {
    match c {
        AudioCodec::Ac3 | AudioCodec::Eac3 | AudioCodec::TrueHd => "A_AC3",
        AudioCodec::Dts | AudioCodec::DtsHd => "A_DTS",
        AudioCodec::Lpcm => "A_LPCM",
        AudioCodec::Other => "A_AC3",
    }
}

/// Opzione di tsMuxeR che rimette una traccia di un MKV in sincrono col video.
fn timeshift(spec: &JobSpec, pid: u16) -> String {
    spec.mkv
        .iter()
        .flat_map(|m| &m.shifts_ms)
        .find(|(n, ms)| *n == pid && *ms != 0)
        .map_or(String::new(), |(_, ms)| format!(", timeshift={ms}ms"))
}

fn fmt_time(secs: f64) -> String {
    let ms = (secs * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// Contenuto del file `.meta` che descrive a tsMuxeR cosa mettere nel disco.
pub fn tsmuxer_meta(spec: &JobSpec) -> String {
    let source = source(spec);
    let sources = &source.files;
    let mut opts = vec![s(
        "MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500",
    )];
    let video_codec = match &spec.reencode {
        Some(r) if output_is_hevc(r, &spec.video) => VideoCodec::Hevc,
        Some(_) => VideoCodec::Avc,
        None => spec.video.codec,
    };
    // L'H.265 esiste solo nei Blu-ray UHD, anche a 1080p.
    opts.push(s(if spec.video.uhd || video_codec == VideoCodec::Hevc {
        "--blu-ray-v3"
    } else {
        "--blu-ray"
    }));
    if !spec.chapters_secs.is_empty() {
        let ch: Vec<String> = spec.chapters_secs.iter().map(|c| fmt_time(*c)).collect();
        opts.push(format!("--custom-chapters={}", ch.join(";")));
    }
    let mut lines = vec![opts.join(" ")];

    let codec = tsmuxer_codec_video(video_codec);
    if spec.reencode.is_some() {
        let mut l = format!(
            "{codec}, \"{}\", insertSEI, contSPS",
            path_str(&video_es_path(spec))
        );
        if let Some(fps) = &spec.video.fps {
            l.push_str(&format!(", fps={fps}"));
        }
        lines.push(l);
    } else if spec.mkv.is_some() {
        let mut l = format!("{codec}, {sources}, track={}", spec.video.pid);
        // Negli MKV le intestazioni stanno spesso solo all'inizio del file: il
        // disco le vuole a ogni punto di accesso.
        if matches!(video_codec, VideoCodec::Avc | VideoCodec::Hevc) {
            l.push_str(", insertSEI, contSPS");
            if let Some(fps) = &spec.video.fps {
                l.push_str(&format!(", fps={fps}"));
            }
        }
        lines.push(l);
    } else {
        lines.push(format!(
            "{codec}, {sources}, track={}",
            source.pid(spec.video.pid)
        ));
        for pid in &spec.extra_video_pids {
            lines.push(format!("{codec}, {sources}, track={}", source.pid(*pid)));
        }
    }

    for (i, a) in spec.audio.iter().enumerate() {
        let lang = a
            .language
            .as_deref()
            .map(|l| format!(", lang={l}"))
            .unwrap_or_default();
        // Con `default` il disco imposta la traccia all'avvio: senza, il lettore
        // sceglierebbe in base alla sua lingua preferita.
        let default = if i == 0 { ", default" } else { "" };
        let lang = lang + &timeshift(spec, a.pid) + default;
        if a.convert_to_ac3_kbps.is_some() {
            lines.push(format!(
                "A_AC3, \"{}\"{lang}",
                path_str(&audio_es_path(spec, a.pid))
            ));
        } else if let Some(j) = truehd_join(spec, a) {
            lines.push(format!("A_AC3, \"{}\"{lang}", path_str(&j.out)));
        } else if let Some((path, _)) = extracted_path(spec, a.pid) {
            lines.push(format!(
                "{}, \"{}\"{lang}",
                tsmuxer_codec_audio(a.codec),
                path_str(&path)
            ));
        } else {
            lines.push(format!(
                "{}, {sources}, track={}{lang}",
                tsmuxer_codec_audio(a.codec),
                source.pid(a.pid)
            ));
        }
    }
    for sub in &spec.subtitles {
        let lang = sub
            .language
            .as_deref()
            .map(|l| format!(", lang={l}"))
            .unwrap_or_default();
        let lang = lang + &timeshift(spec, sub.pid);
        if sub.text.is_some() {
            let (w, h) = spec.mkv.as_ref().map_or((1920, 1080), |m| m.graphics);
            lines.push(format!(
                "S_TEXT/UTF8, \"{}\", font-name=\"Arial\", font-size={}, \
                 font-color=0xffffffff, bottom-offset={}, font-border={}, text-align=center, \
                 video-width={w}, video-height={h}, fps={}{lang}",
                path_str(&subtitle_path(spec, sub.pid)),
                h * 55 / 1080,
                h * 60 / 1080,
                (h * 4 / 1080).max(2),
                spec.video.fps.as_deref().unwrap_or("23.976"),
            ));
            continue;
        }
        if let Some((path, _)) = extracted_path(spec, sub.pid) {
            lines.push(format!("S_HDMV/PGS, \"{}\"{lang}", path_str(&path)));
            continue;
        }
        lines.push(format!(
            "S_HDMV/PGS, {sources}, track={}{lang}",
            source.pid(sub.pid)
        ));
    }
    lines.join("\n") + "\n"
}

/// Posizione nel disco dei sottotitoli visibili da subito.
fn start_position(spec: &JobSpec) -> Option<usize> {
    let pid = spec.start_subtitle?;
    spec.subtitles.iter().position(|t| t.pid == pid)
}

fn start_subtitles(spec: &JobSpec) -> StartSubtitles {
    match start_position(spec) {
        Some(i) => StartSubtitles::Shown(i as u16 + 1),
        None if spec.subtitles.is_empty() => StartSubtitles::None,
        None => StartSubtitles::Hidden,
    }
}

/// Converte audio e sottotitoli di un MKV leggendo il file una volta sola.
fn mkv_conversion_step(spec: &JobSpec) -> Option<Step> {
    let mut outputs = Vec::new();
    let trim_secs = spec.mkv.as_ref().map_or(0.0, |m| m.trim_secs);
    let trim = if trim_secs > 0.0 {
        vec![s("-ss"), format!("{trim_secs:.3}")]
    } else {
        Vec::new()
    };
    let mut joins = Vec::new();
    for a in &spec.audio {
        let Some(j) = truehd_join(spec, a) else {
            continue;
        };
        outputs.extend([s("-map"), pid_map(spec, a.pid), s("-c"), s("copy")]);
        outputs.extend([s("-f"), s("truehd"), path_str(&j.truehd)]);
        outputs.extend([s("-map"), pid_map(spec, a.pid), s("-c:a"), s("ac3")]);
        outputs.extend([s("-b:a"), format!("{}k", j.core_kbps), s("-ar"), s("48000")]);
        outputs.extend([s("-ac"), s(a.ac3_channels(j.core_kbps))]);
        outputs.extend([s("-f"), s("ac3"), path_str(&j.core)]);
        joins.push(j);
    }
    let copied = spec
        .audio
        .iter()
        .filter(|a| a.convert_to_ac3_kbps.is_none() && truehd_join(spec, a).is_none());
    let pgs = spec.subtitles.iter().filter(|t| t.text.is_none());
    for pid in copied.map(|a| a.pid).chain(pgs.map(|t| t.pid)) {
        if let Some((path, format)) = extracted_path(spec, pid) {
            outputs.extend([s("-map"), pid_map(spec, pid), s("-c"), s("copy")]);
            outputs.extend(trim.clone());
            outputs.extend([s("-f"), s(format), path_str(&path)]);
        }
    }
    for t in &spec.audio {
        let Some(kbps) = t.convert_to_ac3_kbps else {
            continue;
        };
        outputs.extend([s("-map"), pid_map(spec, t.pid)]);
        // Il file estratto non ha tempi: i silenzi si riempiono, così l'audio
        // resta in sincrono anche se nell'MKV parte dopo il video.
        outputs.extend([s("-af"), s("aresample=async=1:first_pts=0")]);
        outputs.extend([s("-c:a"), s("ac3"), s("-b:a"), format!("{kbps}k")]);
        outputs.extend([s("-ar"), s("48000"), s("-ac"), s(t.ac3_channels(kbps))]);
        outputs.extend(trim.clone());
        outputs.extend([s("-f"), s("ac3"), path_str(&audio_es_path(spec, t.pid))]);
    }
    for t in &spec.subtitles {
        let codec = match t.text {
            Some(TextSubtitle::Srt) => "copy",
            Some(TextSubtitle::Styled) => "text",
            None => continue,
        };
        outputs.extend([s("-map"), pid_map(spec, t.pid), s("-c:s"), s(codec)]);
        outputs.extend(trim.clone());
        outputs.extend([s("-f"), s("srt"), path_str(&subtitle_path(spec, t.pid))]);
    }
    if outputs.is_empty() {
        return None;
    }
    let mut args = ffmpeg_common(spec);
    args.extend(outputs);
    Some(Step {
        label: s("Preparazione di audio e sottotitoli"),
        tool: Tool::Ffmpeg,
        args,
        progress: ProgressKind::Ffmpeg {
            duration_secs: spec.duration_secs,
        },
        weight: 0.1,
        write_files: Vec::new(),
        startup: None,
        joins,
    })
}

/// Traduce un lavoro nella sequenza di comandi da eseguire.
pub fn build_steps(spec: &JobSpec) -> Result<Vec<Step>, BuildError> {
    let concat = if spec.mkv.is_some() {
        Vec::new()
    } else if spec.segments.is_empty() {
        return Err(BuildError::NoFiles);
    } else if uses_intermediate(spec) {
        Vec::new()
    } else {
        vec![(
            ffconcat_path(spec),
            ffconcat(&spec.segments, &concat_pids(spec)),
        )]
    };
    let dur = spec.duration_secs;
    let mut steps = Vec::new();

    if needs_cutting(spec) {
        let n = spec.segments.len();
        for i in 0..n {
            let meta_path = spec.work_dir.join(format!("pezzo_{i:03}.meta"));
            steps.push(Step {
                label: format!("Taglio del pezzo {} di {n}", i + 1),
                tool: Tool::TsMuxer,
                args: vec![path_str(&meta_path), path_str(&piece_path(spec, i))],
                progress: ProgressKind::TsMuxer,
                weight: 0.15 / n as f64,
                write_files: vec![(meta_path, piece_meta(spec, i))],
                startup: None,
                joins: Vec::new(),
            });
        }
    }

    if uses_intermediate(spec) {
        let meta_path = spec.work_dir.join("titolo.meta");
        steps.push(Step {
            label: s("Estrazione del film dal disco"),
            tool: Tool::TsMuxer,
            args: vec![path_str(&meta_path), path_str(&intermediate_path(spec))],
            progress: ProgressKind::TsMuxer,
            weight: 0.1,
            write_files: vec![(meta_path, intermediate_meta(spec))],
            startup: None,
            joins: Vec::new(),
        });
    }

    if let Some(r) = spec.reencode.as_ref().filter(|r| r.encoder.is_gpu()) {
        steps.push(Step {
            label: format!("Ricodifica video con {}", r.encoder.name()),
            tool: r.encoder.tool(),
            args: gpu_encoder_args(spec, r),
            progress: ProgressKind::Frames {
                total_frames: expected_frames(spec),
            },
            weight: 1.0,
            write_files: concat.clone(),
            startup: None,
            joins: Vec::new(),
        });
    } else if let Some(r) = &spec.reencode {
        let out = video_es_path(spec);
        let format = if r.encoder == Encoder::X264 {
            "h264"
        } else {
            "hevc"
        };
        let (lib, pix) = match (r.encoder, r.hdr.is_some() || spec.video.uhd) {
            (Encoder::X264, _) => ("libx264", "yuv420p"),
            (_, true) => ("libx265", "yuv420p10le"),
            (_, false) => ("libx265", "yuv420p"),
        };
        let stats = spec.work_dir.join("passlog");
        let passes: Vec<Option<(u8, &Path)>> = if r.two_pass {
            vec![Some((1, &stats)), Some((2, &stats))]
        } else {
            vec![None]
        };
        let n_passes = passes.len();
        for pass in passes {
            let mut a = ffmpeg_common(spec);
            a.extend([
                s("-map"),
                pid_map(spec, spec.video.pid),
                s("-an"),
                s("-sn"),
                s("-dn"),
            ]);
            a.extend([
                s("-c:v"),
                s(lib),
                s("-preset"),
                r.preset.clone(),
                s("-pix_fmt"),
                s(pix),
            ]);
            a.extend([s("-b:v"), format!("{}k", r.video_kbps)]);
            let mut filters = Vec::new();
            if r.deinterlace {
                filters.push(s("yadif"));
            }
            if r.resize_720 && !spec.video.uhd {
                filters.push(s("scale=1280:720"));
            }
            if let Some(f) = &r.frame {
                filters.extend(f.ffmpeg_filters());
            }
            if !filters.is_empty() {
                a.extend([s("-vf"), filters.join(",")]);
            }
            // Stessa cadenza fissa in entrambe le passate: ai punti di giunzione tra
            // i pezzi FFmpeg potrebbe altrimenti duplicare fotogrammi in modo diverso,
            // e la seconda passata di x265 fallirebbe.
            // Gli fps restano quelli della sorgente: si forzano solo quando la
            // playlist li indica, altrimenti FFmpeg tiene quelli del flusso.
            a.extend([s("-fps_mode"), s("cfr")]);
            if spec.video.fps.is_some() {
                a.extend([s("-r"), exact_rate(spec.video.fps.as_deref())]);
            }
            let (key, params) = encoder_params(r, &spec.video, pass);
            a.extend([key, params]);
            let first_of_two = matches!(pass, Some((1, _))) && n_passes == 2;
            if first_of_two {
                a.extend([
                    s("-f"),
                    s("null"),
                    s(if cfg!(windows) { "NUL" } else { "/dev/null" }),
                ]);
            } else {
                a.extend([s("-f"), s(format), path_str(&out)]);
            }
            let label = match pass {
                Some((n, _)) => format!("Ricodifica video, passata {n} di 2"),
                None => s("Ricodifica video"),
            };
            steps.push(Step {
                label,
                tool: Tool::Ffmpeg,
                args: a,
                progress: ProgressKind::Ffmpeg { duration_secs: dur },
                weight: if first_of_two { 0.6 } else { 1.0 },
                write_files: concat.clone(),
                startup: None,
                joins: Vec::new(),
            });
        }
    }

    if spec.mkv.is_some() {
        steps.extend(mkv_conversion_step(spec));
    }
    // Nel file MKV l'audio HD entra così com'è: la conversione serve solo al disco.
    let convert_audio = spec.output != Output::Mkv && spec.mkv.is_none();
    for t in spec.audio.iter().filter(|_| convert_audio) {
        if let Some(kbps) = t.convert_to_ac3_kbps {
            let mut a = ffmpeg_common(spec);
            a.extend([
                s("-map"),
                pid_map(spec, t.pid),
                s("-vn"),
                s("-sn"),
                s("-dn"),
            ]);
            a.extend([
                s("-c:a"),
                s("ac3"),
                s("-b:a"),
                format!("{kbps}k"),
                // L'audio convertito parte dallo stesso istante del video e
                // copre eventuali buchi con silenzio, così resta in sincrono.
                s("-af"),
                s("aresample=async=1:first_pts=0"),
                s("-f"),
                s("ac3"),
            ]);
            // Sotto i 256 kbps il Dolby Digital si fa in stereo; altrimenti FFmpeg
            // tiene i canali della sorgente (riducendo un 7.1 a 5.1).
            if kbps < 256 {
                a.extend([s("-ac"), s("2")]);
            }
            a.push(path_str(&audio_es_path(spec, t.pid)));
            steps.push(Step {
                label: format!(
                    "Conversione audio {} in Dolby Digital",
                    t.language.as_deref().unwrap_or("?")
                ),
                tool: Tool::Ffmpeg,
                args: a,
                progress: ProgressKind::Ffmpeg { duration_secs: dur },
                weight: 0.05,
                write_files: concat.clone(),
                startup: None,
                joins: Vec::new(),
            });
        }
    }

    match spec.output {
        Output::BdmvFolder | Output::Iso => {
            let meta_path = spec.work_dir.join("bdking.meta");
            steps.push(Step {
                label: s("Creazione della struttura Blu-ray"),
                tool: Tool::TsMuxer,
                args: vec![path_str(&meta_path), path_str(&spec.out_path)],
                progress: ProgressKind::TsMuxer,
                weight: 0.15,
                write_files: vec![(meta_path, tsmuxer_meta(spec))],
                startup: (!spec.audio.is_empty()).then(|| StartupFix {
                    disc: spec.out_path.clone(),
                    subtitles: start_subtitles(spec),
                }),
                joins: Vec::new(),
            });
        }
        Output::Mkv => {
            if spec.reencode.is_some() {
                return Err(BuildError::Unsupported);
            }
            let mut a = ffmpeg_common(spec);
            a.extend([s("-map"), pid_map(spec, spec.video.pid)]);
            for t in &spec.audio {
                a.extend([s("-map"), pid_map(spec, t.pid)]);
            }
            for t in &spec.subtitles {
                a.extend([s("-map"), pid_map(spec, t.pid)]);
            }
            if !spec.audio.is_empty() {
                a.extend([s("-disposition:a"), s("0")]);
                a.extend([s("-disposition:a:0"), s("default")]);
            }
            if !spec.subtitles.is_empty() {
                a.extend([s("-disposition:s"), s("0")]);
            }
            if let Some(i) = start_position(spec) {
                a.extend([format!("-disposition:s:{i}"), s("default")]);
            }
            a.extend([
                s("-c"),
                s("copy"),
                s("-f"),
                s("matroska"),
                path_str(&spec.out_path),
            ]);
            steps.push(Step {
                label: s("Creazione del file MKV"),
                tool: Tool::Ffmpeg,
                args: a,
                progress: ProgressKind::Ffmpeg { duration_secs: dur },
                weight: 0.15,
                write_files: concat.clone(),
                startup: None,
                joins: Vec::new(),
            });
        }
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(reencode: Option<Reencode>, output: Output) -> JobSpec {
        JobSpec {
            mkv: None,
            segments: vec![
                Segment {
                    path: PathBuf::from("/src/BDMV/STREAM/00001.m2ts"),
                    in_secs: 600.0,
                    out_secs: 3000.0,
                    clip_start_secs: None,
                    clip_end_secs: None,
                },
                Segment {
                    path: PathBuf::from("/src/BDMV/STREAM/00002.m2ts"),
                    in_secs: 600.0,
                    out_secs: 6600.0,
                    clip_start_secs: None,
                    clip_end_secs: None,
                },
            ],
            playlist: Some(PathBuf::from("/src/BDMV/PLAYLIST/00800.mpls")),
            duration_secs: 8400.0,
            chapters_secs: vec![0.0, 312.5],
            video: VideoTrack {
                pid: 0x1011,
                codec: VideoCodec::Hevc,
                fps: Some(s("23.976")),
                uhd: true,
            },
            extra_video_pids: vec![0x1015],
            audio: vec![
                AudioTrack {
                    pid: 0x1100,
                    codec: AudioCodec::TrueHd,
                    language: Some(s("eng")),
                    convert_to_ac3_kbps: None,
                    channels: None,
                },
                AudioTrack {
                    pid: 0x1101,
                    codec: AudioCodec::DtsHd,
                    language: Some(s("ita")),
                    convert_to_ac3_kbps: Some(640),
                    channels: None,
                },
            ],
            subtitles: vec![SubtitleTrack {
                pid: 0x1200,
                language: Some(s("ita")),
                text: None,
            }],
            start_subtitle: None,
            reencode,
            output,
            out_path: PathBuf::from("/out/FILM"),
            work_dir: PathBuf::from("/tmp/work"),
        }
    }

    /// Percorso nella cartella di lavoro con il separatore del sistema.
    fn work(name: &str) -> String {
        path_str(&PathBuf::from("/tmp/work").join(name))
    }

    fn x265() -> Reencode {
        Reencode {
            encoder: Encoder::X265,
            video_kbps: 42_000,
            two_pass: true,
            preset: s("slow"),
            hdr: Some(HdrMeta {
                master_display: Some(s("G(1,2)B(3,4)R(5,6)WP(7,8)L(9,10)")),
                max_cll: Some(s("1000,400")),
            }),
            resize_720: false,
            deinterlace: false,
            quality: 3,
            frame: None,
        }
    }

    #[test]
    fn start_subtitle_is_optional() {
        let mut sp = spec(None, Output::Mkv);
        sp.subtitles.push(SubtitleTrack {
            pid: 0x1201,
            language: Some(s("ita")),
            text: None,
        });
        let args = |sp: &JobSpec| build_steps(sp).unwrap().last().unwrap().args.join(" ");
        assert_eq!(start_subtitles(&sp), StartSubtitles::Hidden);
        assert!(!args(&sp).contains("-disposition:s:"));
        sp.start_subtitle = Some(0x1201);
        assert_eq!(start_subtitles(&sp), StartSubtitles::Shown(2));
        assert!(args(&sp).contains("-disposition:s 0 -disposition:s:1 default"));
        sp.subtitles.clear();
        assert_eq!(start_subtitles(&sp), StartSubtitles::None);
    }

    #[test]
    fn nvenc_reads_intermediate_and_keeps_hdr10() {
        let mut r = x265();
        r.encoder = Encoder::NvEnc;
        let sp = spec(Some(r), Output::Iso);
        let steps = build_steps(&sp).unwrap();
        // Estrazione, un solo passo video (le due passate le fa NVEnc), AC3, tsMuxeR.
        assert_eq!(steps.len(), 4);
        let a = steps[1].args.join(" ");
        assert_eq!(steps[1].tool, Tool::NvEncC);
        // 8400 s a 23.976 fps.
        assert_eq!(
            steps[1].progress,
            ProgressKind::Frames {
                total_frames: 201_399
            }
        );
        assert!(a.starts_with(&format!(
            "--avhw -i {} --avsync forcecfr",
            work("titolo.m2ts")
        )));
        assert!(!a.contains("concat"));
        assert!(a.contains("-c hevc --vbr 42000"));
        assert!(a.contains("--multipass 2pass-full"));
        assert!(a.contains("--output-depth 10"));
        assert!(a.contains("--master-display copy --max-cll copy"));
        assert!(a.contains("--level 5.1 --tier high"));
        assert!(a.ends_with(&format!("-o {}", work("video.hevc"))));
        let meta = tsmuxer_meta(&sp);
        assert!(meta.contains(&format!("V_MPEGH/ISO/HEVC, \"{}\"", work("video.hevc"))));
    }

    #[test]
    fn gpu_keeps_h264_for_1080p_avc() {
        let mut sp = spec(None, Output::Iso);
        sp.video = VideoTrack {
            pid: 0x1011,
            codec: VideoCodec::Avc,
            fps: Some(s("23.976")),
            uhd: false,
        };
        let mut r = x265();
        r.encoder = Encoder::QsvEnc;
        r.hdr = None;
        r.resize_720 = true;
        r.quality = 4;
        sp.reencode = Some(r);
        let a = build_steps(&sp).unwrap()[1].args.join(" ");
        assert!(a.contains("-c h264"));
        assert!(a.contains("--quality best"));
        assert!(a.contains("--output-res 1280x720"));
        assert!(!a.contains("--output-depth"));
        assert!(video_es_path(&sp).ends_with("video.264"));
    }

    #[test]
    fn remux_meta_keeps_original_streams() {
        let m = tsmuxer_meta(&spec(None, Output::BdmvFolder));
        let lines: Vec<&str> = m.lines().collect();
        assert!(lines[0].starts_with("MUXOPT"));
        assert!(lines[0].contains("--blu-ray-v3"));
        assert!(lines[0].contains("--custom-chapters=00:00:00.000;00:05:12.500"));
        let src = "\"/src/BDMV/PLAYLIST/00800.mpls\"";
        assert_eq!(lines[1], format!("V_MPEGH/ISO/HEVC, {src}, track=4113"));
        assert_eq!(lines[2], format!("V_MPEGH/ISO/HEVC, {src}, track=4117"));
        assert_eq!(
            lines[3],
            format!("A_AC3, {src}, track=4352, lang=eng, default")
        );
        assert_eq!(
            lines[4],
            format!("A_AC3, \"{}\", lang=ita", work("audio_1101.ac3"))
        );
        assert_eq!(lines[5], format!("S_HDMV/PGS, {src}, track=4608, lang=ita"));
    }

    #[test]
    fn without_playlist_tsmuxer_joins_files() {
        let mut sp = spec(None, Output::BdmvFolder);
        sp.playlist = None;
        let m = tsmuxer_meta(&sp);
        assert!(m.contains(
            "\"/src/BDMV/STREAM/00001.m2ts\"+\"/src/BDMV/STREAM/00002.m2ts\", track=4113"
        ));
    }

    #[test]
    fn remux_steps_extract_convert_audio_and_mux() {
        let sp = spec(None, Output::Iso);
        let steps = build_steps(&sp).unwrap();
        assert_eq!(steps.len(), 3);
        // 1. tsMuxeR estrae dalla playlist video e audio da convertire.
        assert_eq!(steps[0].tool, Tool::TsMuxer);
        assert_eq!(steps[0].args[1], work("titolo.m2ts"));
        let src = "\"/src/BDMV/PLAYLIST/00800.mpls\"";
        assert_eq!(
            steps[0].write_files[0].1,
            format!(
                "MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500\n\
                 V_MPEGH/ISO/HEVC, {src}, track=4113\n\
                 A_DTS, {src}, track=4353\n"
            )
        );
        // 2. FFmpeg converte l'audio dal file intermedio, allineato al video.
        let a = &steps[1].args;
        assert_eq!(steps[1].tool, Tool::Ffmpeg);
        assert!(a.contains(&work("titolo.m2ts")));
        assert!(a.contains(&s("0:a:0")));
        assert!(a.contains(&s("aresample=async=1:first_pts=0")));
        assert!(!a.contains(&s("concat")));
        assert!(steps[1].write_files.is_empty());
        // 3. tsMuxeR crea il disco.
        assert_eq!(steps[2].tool, Tool::TsMuxer);
    }

    #[test]
    fn partial_clips_are_cut_then_joined() {
        let mut sp = spec(None, Output::Iso);
        sp.audio[1].convert_to_ac3_kbps = None;
        // Il primo pezzo usa tutto il clip, il secondo solo una parte.
        sp.segments[0].clip_start_secs = Some(600.0);
        sp.segments[0].clip_end_secs = Some(3000.0);
        sp.segments[1].clip_start_secs = Some(500.0);
        sp.segments[1].clip_end_secs = Some(7000.0);
        assert!(needs_cutting(&sp));
        let steps = build_steps(&sp).unwrap();
        assert_eq!(steps.len(), 3, "2 tagli + disco");
        let m0 = &steps[0].write_files[0].1;
        assert!(!m0.contains("--cut-start"), "{m0}");
        let m1 = &steps[1].write_files[0].1;
        assert!(
            m1.contains("--cut-start=100000ms --cut-end=6100000ms"),
            "{m1}"
        );
        assert!(m1.contains("\"/src/BDMV/STREAM/00002.m2ts\", track=4117"));
        assert!(m1.contains("A_DTS, \"/src/BDMV/STREAM/00002.m2ts\", track=4353"));
        let meta = tsmuxer_meta(&sp);
        let joined = format!(
            "\"{}\"+\"{}\"",
            work("pezzo_000.m2ts"),
            work("pezzo_001.m2ts")
        );
        assert!(meta.contains(&format!("V_MPEGH/ISO/HEVC, {joined}, track=4113")));
        assert!(meta.contains(&format!("V_MPEGH/ISO/HEVC, {joined}, track=4114")));
        assert!(meta.contains(&format!("A_DTS, {joined}, track=4353, lang=ita")));
        assert!(meta.contains(&format!("S_HDMV/PGS, {joined}, track=4608, lang=ita")));
        assert!(!meta.contains("00800.mpls"));
    }

    #[test]
    fn repeated_clip_needs_cutting() {
        let mut sp = spec(None, Output::Iso);
        sp.segments[1].path = sp.segments[0].path.clone();
        assert!(needs_cutting(&sp));
    }

    #[test]
    fn plain_copy_needs_no_intermediate() {
        let mut sp = spec(None, Output::Iso);
        sp.audio[1].convert_to_ac3_kbps = None;
        let steps = build_steps(&sp).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].tool, Tool::TsMuxer);
    }

    #[test]
    fn reencode_uhd_uses_x265_hdr10_two_pass() {
        let sp = spec(Some(x265()), Output::BdmvFolder);
        let steps = build_steps(&sp).unwrap();
        assert_eq!(steps.len(), 5, "estrazione + 2 passate + audio + mux");
        let p1 = &steps[1].args;
        let p2 = &steps[2].args;
        assert!(p1.contains(&s("null")));
        assert!(p1.contains(&s("0:v:0")));
        // Gli fps restano quelli della sorgente.
        assert!(p2.windows(2).any(|w| w[0] == "-r" && w[1] == "24000/1001"));
        assert!(p2.contains(&work("video.hevc")));
        assert!(p2.contains(&s("yuv420p10le")));
        assert!(p2.contains(&s("42000k")));
        let params = &p2[p2.iter().position(|a| a == "-x265-params").unwrap() + 1];
        for want in [
            "uhd-bd=1",
            "hdr10=1",
            "transfer=smpte2084",
            "master-display=G(1,2)",
            "max-cll=1000,400",
            "pass=2",
            "keyint=24",
        ] {
            assert!(params.contains(want), "manca {want} in {params}");
        }
        let meta = tsmuxer_meta(&sp);
        let want = format!(
            "V_MPEGH/ISO/HEVC, \"{}\", insertSEI, contSPS, fps=23.976",
            work("video.hevc")
        );
        assert!(meta.contains(&want));
        assert!(
            !meta.contains("track=4113"),
            "il video originale non va rimesso"
        );
        assert!(
            !meta.contains("track=4117"),
            "il layer Dolby Vision non vale per il video ricodificato"
        );
    }

    #[test]
    fn x264_for_1080p_is_bluray_compatible() {
        let mut sp = spec(None, Output::BdmvFolder);
        sp.video = VideoTrack {
            pid: 0x1011,
            codec: VideoCodec::Vc1,
            fps: Some(s("23.976")),
            uhd: false,
        };
        sp.reencode = Some(Reencode {
            encoder: Encoder::X264,
            video_kbps: 18_000,
            two_pass: false,
            preset: s("slow"),
            hdr: None,
            resize_720: false,
            deinterlace: false,
            quality: 3,
            frame: None,
        });
        let steps = build_steps(&sp).unwrap();
        let a = &steps[1].args;
        let params = &a[a.iter().position(|x| x == "-x264-params").unwrap() + 1];
        assert!(params.contains("bluray-compat=1") && params.contains("level=4.1"));
        assert!(a.contains(&work("video.264")));
        assert!(tsmuxer_meta(&sp).contains("--blu-ray "));
    }

    #[test]
    fn mkv_copy_maps_all_kept_pids() {
        let steps = build_steps(&spec(None, Output::Mkv)).unwrap();
        let last = steps.last().unwrap();
        for pid in ["0:0", "0:1", "0:3"] {
            assert!(last.args.contains(&s(pid)), "{pid}");
        }
        assert!(matches!(
            build_steps(&spec(Some(x265()), Output::Mkv)),
            Err(BuildError::Unsupported)
        ));
    }
}
