//! Playlist Blu-ray (`BDMV/PLAYLIST/*.mpls`).

use serde::Serialize;

use crate::reader::Reader;
use crate::{ticks_to_secs, Codec, Error};

#[derive(Debug, Clone, Serialize)]
pub struct Playlist {
    /// Versione del formato, ad esempio "0200" (BD) o "0300" (UHD).
    pub version: String,
    pub items: Vec<PlayItem>,
    pub marks: Vec<PlaylistMark>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlayItem {
    /// Nome del clip senza estensione, ad esempio "00001" per `STREAM/00001.m2ts`.
    pub clip: String,
    pub in_time: u32,
    pub out_time: u32,
    pub connection_condition: u8,
    pub angles: Vec<String>,
    pub streams: StreamTable,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StreamTable {
    pub video: Vec<Stream>,
    pub audio: Vec<Stream>,
    pub subtitles: Vec<Stream>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stream {
    pub pid: Option<u16>,
    pub codec: Codec,
    /// Codice lingua ISO 639-2 ("ita", "eng"...), assente per il video.
    pub language: Option<String>,
    /// Solo video: risoluzione (vedi [`crate::video_format_name`]).
    pub video_format: Option<u8>,
    /// Solo video: codice della frequenza dei fotogrammi (vedi [`crate::frame_rate_str`]).
    pub frame_rate: Option<u8>,
    /// Solo video HEVC dei dischi UHD: 0 SDR, 1 HDR10, 2 Dolby Vision.
    pub dynamic_range: Option<u8>,
}

impl Stream {
    pub fn is_uhd(&self) -> bool {
        self.video_format == Some(8)
    }

    pub fn dynamic_range_name(&self) -> Option<&'static str> {
        self.dynamic_range.map(|d| match d {
            0 => "SDR",
            1 => "HDR10",
            2 => "Dolby Vision",
            _ => "HDR",
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaylistMark {
    pub mark_type: u8,
    pub play_item: u16,
    pub time: u32,
}

impl PlaylistMark {
    pub fn is_chapter(&self) -> bool {
        self.mark_type == 1
    }
}

impl PlayItem {
    pub fn duration_ticks(&self) -> u64 {
        u64::from(self.out_time.saturating_sub(self.in_time))
    }
}

impl Playlist {
    pub fn parse(buf: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(buf);
        let magic = r.ascii(4)?;
        if magic != "MPLS" {
            return Err(Error::BadMagic {
                expected: "MPLS",
                found: magic,
            });
        }
        let version = r.ascii(4)?;
        let playlist_start = r.u32()? as usize;
        let mark_start = r.u32()? as usize;

        let items = parse_playlist(buf, playlist_start)?;
        let marks = parse_marks(buf, mark_start)?;
        Ok(Self {
            version,
            items,
            marks,
        })
    }

    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        Self::parse(&std::fs::read(path)?)
    }

    pub fn duration_ticks(&self) -> u64 {
        self.items.iter().map(PlayItem::duration_ticks).sum()
    }

    pub fn duration_secs(&self) -> f64 {
        ticks_to_secs(self.duration_ticks())
    }

    /// Inizio dei capitoli in secondi dall'inizio del titolo.
    pub fn chapter_times_secs(&self) -> Vec<f64> {
        let mut offsets = Vec::with_capacity(self.items.len());
        let mut acc = 0u64;
        for it in &self.items {
            offsets.push(acc);
            acc += it.duration_ticks();
        }
        self.marks
            .iter()
            .filter(|m| m.is_chapter())
            .filter_map(|m| {
                let item = self.items.get(m.play_item as usize)?;
                let rel = u64::from(m.time.saturating_sub(item.in_time));
                Some(ticks_to_secs(offsets[m.play_item as usize] + rel))
            })
            .collect()
    }

    pub fn chapters(&self) -> usize {
        self.marks.iter().filter(|m| m.is_chapter()).count()
    }

    /// Stream del primo PlayItem, che di solito valgono per tutta la playlist.
    pub fn streams(&self) -> Option<&StreamTable> {
        self.items.first().map(|i| &i.streams)
    }
}

fn parse_playlist(buf: &[u8], start: usize) -> Result<Vec<PlayItem>, Error> {
    let mut r = Reader::at(buf, start)?;
    let _length = r.u32()?;
    r.skip(2)?;
    let n_items = r.u16()?;
    let _n_subpaths = r.u16()?;

    let mut items = Vec::with_capacity(n_items as usize);
    for _ in 0..n_items {
        let len = r.u16()? as usize;
        let body_start = r.pos();
        items.push(parse_play_item(buf, body_start)?);
        r.seek(body_start + len)?;
    }
    Ok(items)
}

fn parse_play_item(buf: &[u8], start: usize) -> Result<PlayItem, Error> {
    let mut r = Reader::at(buf, start)?;
    let clip = r.ascii(5)?;
    let _codec_id = r.ascii(4)?;
    let flags = r.u16()?;
    let is_multi_angle = flags & 0x0010 != 0;
    let connection_condition = (flags & 0x000f) as u8;
    let _stc_id = r.u8()?;
    let in_time = r.u32()?;
    let out_time = r.u32()?;
    r.skip(8)?; // UO_mask_table
    r.skip(1)?; // random_access_flag + riservati
    r.skip(1)?; // still_mode
    r.skip(2)?; // still_time

    let mut angles = Vec::new();
    if is_multi_angle {
        let n_angles = r.u8()?;
        r.skip(1)?;
        for _ in 1..n_angles {
            angles.push(r.ascii(5)?);
            r.skip(4 + 1)?; // codec id + ref_to_STC_id
        }
    }

    let streams = parse_stn_table(&mut r)?;
    Ok(PlayItem {
        clip,
        in_time,
        out_time,
        connection_condition,
        angles,
        streams,
    })
}

fn parse_stn_table(r: &mut Reader<'_>) -> Result<StreamTable, Error> {
    let _len = r.u16()?;
    r.skip(2)?;
    let n_video = r.u8()?;
    let n_audio = r.u8()?;
    let n_pg = r.u8()?;
    let _n_ig = r.u8()?;
    let _n_sec_audio = r.u8()?;
    let _n_sec_video = r.u8()?;
    let n_pip_pg = r.u8()?;
    r.skip(5)?;

    let mut table = StreamTable::default();
    for _ in 0..n_video {
        table.video.push(parse_stream(r)?);
    }
    for _ in 0..n_audio {
        table.audio.push(parse_stream(r)?);
    }
    for _ in 0..(u16::from(n_pg) + u16::from(n_pip_pg)) {
        table.subtitles.push(parse_stream(r)?);
    }
    Ok(table)
}

/// Legge una coppia stream_entry + stream_attributes.
fn parse_stream(r: &mut Reader<'_>) -> Result<Stream, Error> {
    let entry_len = r.u8()? as usize;
    let entry_start = r.pos();
    let entry_type = r.u8()?;
    let pid = match entry_type {
        1 => Some(r.u16()?),
        2 => {
            r.skip(2)?; // ref_to_SubPath_id + ref_to_subClip_entry_id
            Some(r.u16()?)
        }
        3 | 4 => {
            r.skip(1)?;
            Some(r.u16()?)
        }
        _ => None,
    };
    r.seek(entry_start + entry_len)?;

    let attr_len = r.u8()? as usize;
    let attr_start = r.pos();
    let codec = Codec::from_coding_type(r.u8()?);
    let (mut video_format, mut frame_rate, mut dynamic_range) = (None, None, None);
    if codec.is_video() && attr_len >= 2 {
        let b = r.u8()?;
        video_format = Some(b >> 4);
        frame_rate = Some(b & 0x0f);
        if codec == Codec::Hevc && attr_len >= 3 {
            dynamic_range = Some(r.u8()? >> 4);
        }
    }
    let language = if codec.is_audio() {
        r.skip(1)?; // formato + frequenza
        Some(r.ascii(3)?)
    } else if matches!(
        codec,
        Codec::PresentationGraphics | Codec::InteractiveGraphics
    ) {
        Some(r.ascii(3)?)
    } else if codec == Codec::TextSubtitle {
        r.skip(1)?; // set di caratteri
        Some(r.ascii(3)?)
    } else {
        None
    };
    r.seek(attr_start + attr_len)?;
    Ok(Stream {
        pid,
        codec,
        language,
        video_format,
        frame_rate,
        dynamic_range,
    })
}

fn parse_marks(buf: &[u8], start: usize) -> Result<Vec<PlaylistMark>, Error> {
    if start == 0 {
        return Ok(Vec::new());
    }
    let mut r = Reader::at(buf, start)?;
    let _length = r.u32()?;
    let n = r.u16()?;
    let mut marks = Vec::with_capacity(n as usize);
    for _ in 0..n {
        r.skip(1)?;
        let mark_type = r.u8()?;
        let play_item = r.u16()?;
        let time = r.u32()?;
        r.skip(2 + 4)?; // entry_ES_PID + duration
        marks.push(PlaylistMark {
            mark_type,
            play_item,
            time,
        });
    }
    Ok(marks)
}
