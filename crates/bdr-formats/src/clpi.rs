//! Informazioni sui clip (`BDMV/CLIPINF/*.clpi`).

use serde::Serialize;

use crate::reader::Reader;
use crate::{Codec, Error};

#[derive(Debug, Clone, Serialize)]
pub struct ClipInfo {
    pub version: String,
    pub stream_type: u8,
    pub application_type: u8,
    /// Velocità massima del transport stream, in byte al secondo.
    pub ts_recording_rate: u32,
    /// Numero di pacchetti da 192 byte nel file `.m2ts`.
    pub source_packets: u32,
    /// Inizio della presentazione del clip (45 kHz), dalla SequenceInfo.
    pub presentation_start: Option<u32>,
    /// Fine della presentazione del clip (45 kHz).
    pub presentation_end: Option<u32>,
    pub streams: Vec<ClipStream>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClipStream {
    pub pid: u16,
    pub codec: Codec,
    pub language: Option<String>,
}

impl ClipInfo {
    pub fn parse(buf: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(buf);
        let magic = r.ascii(4)?;
        if magic != "HDMV" {
            return Err(Error::BadMagic {
                expected: "HDMV",
                found: magic,
            });
        }
        let version = r.ascii(4)?;
        let sequence_info_start = r.u32()? as usize;
        let program_info_start = r.u32()? as usize;

        r.seek(40)?;
        let _length = r.u32()?;
        r.skip(2)?;
        let stream_type = r.u8()?;
        let application_type = r.u8()?;
        r.skip(4)?;
        let ts_recording_rate = r.u32()?;
        let source_packets = r.u32()?;

        let streams = parse_program_info(buf, program_info_start)?;
        // La SequenceInfo non è indispensabile: se è illeggibile la ignoriamo.
        let (presentation_start, presentation_end) =
            parse_sequence_info(buf, sequence_info_start).unwrap_or((None, None));
        Ok(Self {
            version,
            stream_type,
            application_type,
            ts_recording_rate,
            source_packets,
            presentation_start,
            presentation_end,
            streams,
        })
    }

    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        Self::parse(&std::fs::read(path)?)
    }

    /// Durata del clip in tick a 45 kHz, se nota.
    pub fn duration_ticks(&self) -> Option<u64> {
        match (self.presentation_start, self.presentation_end) {
            (Some(a), Some(b)) if b > a => Some(u64::from(b - a)),
            _ => None,
        }
    }

    /// Dimensione attesa del file `.m2ts` in byte.
    pub fn m2ts_size(&self) -> u64 {
        u64::from(self.source_packets) * 192
    }
}

/// Prima presentazione e ultima fine tra tutte le sequenze STC del clip.
fn parse_sequence_info(buf: &[u8], start: usize) -> Result<(Option<u32>, Option<u32>), Error> {
    let mut r = Reader::at(buf, start)?;
    let _length = r.u32()?;
    r.skip(1)?;
    let n_atc = r.u8()?;
    let (mut first, mut last) = (None, None);
    for _ in 0..n_atc {
        r.skip(4)?; // SPN_ATC_start
        let n_stc = r.u8()?;
        r.skip(1)?; // offset_STC_id
        for _ in 0..n_stc {
            r.skip(2 + 4)?; // PCR_PID + SPN_STC_start
            let start = r.u32()?;
            let end = r.u32()?;
            first.get_or_insert(start);
            last = Some(end);
        }
    }
    Ok((first, last))
}

fn parse_program_info(buf: &[u8], start: usize) -> Result<Vec<ClipStream>, Error> {
    let mut r = Reader::at(buf, start)?;
    let _length = r.u32()?;
    r.skip(1)?;
    let n_programs = r.u8()?;
    let mut streams = Vec::new();
    for _ in 0..n_programs {
        r.skip(4)?; // SPN_program_sequence_start
        r.skip(2)?; // program_map_PID
        let n_streams = r.u8()?;
        r.skip(1)?;
        for _ in 0..n_streams {
            let pid = r.u16()?;
            let len = r.u8()? as usize;
            let body = r.pos();
            let codec = Codec::from_coding_type(r.u8()?);
            let language = if codec.is_audio() || codec == Codec::TextSubtitle {
                r.skip(1)?;
                Some(r.ascii(3)?)
            } else if matches!(
                codec,
                Codec::PresentationGraphics | Codec::InteractiveGraphics
            ) {
                Some(r.ascii(3)?)
            } else {
                None
            };
            r.seek(body + len)?;
            streams.push(ClipStream {
                pid,
                codec,
                language,
            });
        }
    }
    Ok(streams)
}
