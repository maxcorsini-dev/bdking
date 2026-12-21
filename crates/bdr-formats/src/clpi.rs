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
        let _sequence_info_start = r.u32()?;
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
        Ok(Self {
            version,
            stream_type,
            application_type,
            ts_recording_rate,
            source_packets,
            streams,
        })
    }

    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        Self::parse(&std::fs::read(path)?)
    }

    /// Dimensione attesa del file `.m2ts` in byte.
    pub fn m2ts_size(&self) -> u64 {
        u64::from(self.source_packets) * 192
    }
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
