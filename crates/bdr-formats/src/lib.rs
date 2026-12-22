//! Parser dei file di struttura Blu-ray (BDMV).
//!
//! Scritto a partire dalla documentazione pubblica del formato e dal
//! comportamento di progetti aperti (libbluray, FFmpeg). Non contiene, e non
//! conterrà, alcuna funzione di decrittazione: i file devono essere già in chiaro.

mod reader;

pub mod clpi;
pub mod disc;
pub mod edit;
pub mod filter;
pub mod mkv;
pub mod mpls;
pub mod ts;

use serde::Serialize;

/// Frequenza dell'orologio usato da MPLS e CLPI per i tempi (45 kHz).
pub const TICKS_PER_SECOND: u32 = 45_000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("file troncato all'offset {offset}")]
    Truncated { offset: usize },
    #[error("intestazione non valida: attesa {expected:?}, trovata {found:?}")]
    BadMagic {
        expected: &'static str,
        found: String,
    },
    #[error("struttura non prevista: {0}")]
    Unexpected(&'static str),
    #[error(
        "dati non leggibili al byte {offset}: il file è ancora protetto oppure è danneggiato. \
         bdking lavora solo su dischi già in chiaro"
    )]
    NotClear { offset: u64 },
    #[error("operazione annullata")]
    Cancelled,
    #[error("errore di I/O: {0}")]
    Io(#[from] std::io::Error),
}

/// Tipo di codifica di uno stream, come indicato nel campo `stream_coding_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Codec {
    Mpeg1Video,
    Mpeg2Video,
    Avc,
    Mvc,
    Hevc,
    Vc1,
    MpegAudio,
    Lpcm,
    Ac3,
    Dts,
    TrueHd,
    Eac3,
    DtsHdHra,
    DtsHdMa,
    Eac3Secondary,
    DtsHdSecondary,
    PresentationGraphics,
    InteractiveGraphics,
    TextSubtitle,
    Unknown(u8),
}

impl Codec {
    pub fn from_coding_type(t: u8) -> Self {
        match t {
            0x01 => Self::Mpeg1Video,
            0x02 => Self::Mpeg2Video,
            0x1b => Self::Avc,
            0x20 => Self::Mvc,
            0x24 => Self::Hevc,
            0xea => Self::Vc1,
            0x03 | 0x04 => Self::MpegAudio,
            0x80 => Self::Lpcm,
            0x81 => Self::Ac3,
            0x82 => Self::Dts,
            0x83 => Self::TrueHd,
            0x84 => Self::Eac3,
            0x85 => Self::DtsHdHra,
            0x86 => Self::DtsHdMa,
            0xa1 => Self::Eac3Secondary,
            0xa2 => Self::DtsHdSecondary,
            0x90 => Self::PresentationGraphics,
            0x91 => Self::InteractiveGraphics,
            0x92 => Self::TextSubtitle,
            other => Self::Unknown(other),
        }
    }

    pub fn is_video(self) -> bool {
        matches!(
            self,
            Self::Mpeg1Video | Self::Mpeg2Video | Self::Avc | Self::Mvc | Self::Hevc | Self::Vc1
        )
    }

    pub fn is_audio(self) -> bool {
        matches!(
            self,
            Self::MpegAudio
                | Self::Lpcm
                | Self::Ac3
                | Self::Dts
                | Self::TrueHd
                | Self::Eac3
                | Self::DtsHdHra
                | Self::DtsHdMa
                | Self::Eac3Secondary
                | Self::DtsHdSecondary
        )
    }

    /// Audio "HD" che di solito si converte per risparmiare spazio.
    pub fn is_hd_audio(self) -> bool {
        matches!(
            self,
            Self::TrueHd | Self::DtsHdMa | Self::DtsHdHra | Self::Lpcm
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Mpeg1Video => "MPEG-1",
            Self::Mpeg2Video => "MPEG-2",
            Self::Avc => "H.264/AVC",
            Self::Mvc => "H.264/MVC (3D)",
            Self::Hevc => "H.265/HEVC",
            Self::Vc1 => "VC-1",
            Self::MpegAudio => "MPEG Audio",
            Self::Lpcm => "LPCM",
            Self::Ac3 => "Dolby Digital",
            Self::Dts => "DTS",
            Self::TrueHd => "Dolby TrueHD",
            Self::Eac3 => "Dolby Digital Plus",
            Self::DtsHdHra => "DTS-HD HRA",
            Self::DtsHdMa => "DTS-HD MA",
            Self::Eac3Secondary => "DD+ (secondario)",
            Self::DtsHdSecondary => "DTS-HD (secondario)",
            Self::PresentationGraphics => "Sottotitoli PGS",
            Self::InteractiveGraphics => "Menu IG",
            Self::TextSubtitle => "Sottotitoli testo",
            Self::Unknown(_) => "Sconosciuto",
        }
    }
}

/// Converte un tempo a 45 kHz in secondi.
pub fn ticks_to_secs(ticks: u64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND as f64
}

/// Risoluzione dichiarata nel campo `video_format`.
pub fn video_format_name(format: u8) -> &'static str {
    match format {
        1 => "480i",
        2 => "576i",
        3 => "480p",
        4 => "1080i",
        5 => "720p",
        6 => "1080p",
        7 => "576p",
        8 => "2160p",
        _ => "?",
    }
}

/// Fotogrammi al secondo dal campo `frame_rate`, come stringa per tsMuxeR.
pub fn frame_rate_str(rate: u8) -> Option<&'static str> {
    Some(match rate {
        1 => "23.976",
        2 => "24",
        3 => "25",
        4 => "29.97",
        6 => "50",
        7 => "59.94",
        _ => return None,
    })
}
