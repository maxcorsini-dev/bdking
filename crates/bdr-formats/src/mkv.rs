//! Lettura della struttura di un file Matroska (MKV).
//!
//! Serve a due cose che ffprobe non dice: il numero vero di ogni traccia, che è
//! quello usato da tsMuxeR, e quanti byte occupa ogni traccia nel file.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::Ordering;

use crate::ts::Progress;
use crate::Error;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CLUSTER: u32 = 0x1F43_B675;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const SIMPLE_BLOCK: u32 = 0xA3;

/// Oltre questa dimensione l'elenco delle tracce non è credibile.
const MAX_TRACKS_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MkvTrackType {
    Video,
    Audio,
    Subtitle,
    Other,
}

/// Una traccia, nell'ordine in cui il file le elenca.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MkvTrack {
    pub number: u64,
    pub kind: MkvTrackType,
}

/// Intero a lunghezza variabile. Con `keep_marker` resta il bit di lunghezza,
/// come negli identificatori. Restituisce il valore e i byte letti.
fn vint(r: &mut impl Read, max_len: usize, keep_marker: bool) -> std::io::Result<(u64, usize)> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    let len = b[0].leading_zeros() as usize + 1;
    if len > max_len {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut v = u64::from(b[0]);
    if !keep_marker {
        v &= (1 << (8 - len)) - 1;
    }
    for _ in 1..len {
        r.read_exact(&mut b)?;
        v = v << 8 | u64::from(b[0]);
    }
    Ok((v, len))
}

/// Intestazione di un elemento: identificatore, dimensione (`None` se il file
/// non la indica) e byte occupati dall'intestazione.
fn element(r: &mut impl Read) -> std::io::Result<(u32, Option<u64>, u64)> {
    let (id, a) = vint(r, 4, true)?;
    let (size, b) = vint(r, 8, false)?;
    let unknown = size == (1u64 << (7 * b)) - 1;
    Ok((id as u32, (!unknown).then_some(size), (a + b) as u64))
}

struct Walker {
    file: BufReader<File>,
    pos: u64,
    len: u64,
}

impl Walker {
    fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut w = Self {
            file: BufReader::with_capacity(64 << 10, file),
            pos: 0,
            len,
        };
        match w.next() {
            Ok(Some((EBML, Some(size)))) => w.skip(size)?,
            Ok(_) => return Err(not_mkv()),
            Err(Error::Io(e)) if e.kind() != std::io::ErrorKind::InvalidData => {
                return Err(Error::Io(e))
            }
            Err(_) => return Err(not_mkv()),
        }
        Ok(w)
    }

    /// Prossimo elemento, o `None` alla fine del file (anche se troncato).
    fn next(&mut self) -> Result<Option<(u32, Option<u64>)>, Error> {
        if self.pos >= self.len {
            return Ok(None);
        }
        match element(&mut self.file) {
            Ok((id, size, header)) => {
                self.pos += header;
                Ok(Some((id, size)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn skip(&mut self, n: u64) -> Result<(), Error> {
        self.pos = self.pos.saturating_add(n);
        if self.pos >= self.len {
            self.file.seek(SeekFrom::End(0))?;
        } else {
            self.file.seek_relative(n as i64)?;
        }
        Ok(())
    }
}

fn not_mkv() -> Error {
    Error::Unexpected("il file non è un MKV")
}

/// Elenco delle tracce, nell'ordine del file.
pub fn read_tracks(path: &Path) -> Result<Vec<MkvTrack>, Error> {
    let mut w = Walker::open(path)?;
    while let Some((id, size)) = w.next()? {
        match (id, size) {
            (SEGMENT, _) | (CLUSTER, None) => {}
            (TRACKS, Some(size)) if size <= MAX_TRACKS_BYTES => {
                let mut buf = vec![0; size as usize];
                w.file.read_exact(&mut buf)?;
                return parse_tracks(&buf);
            }
            (_, Some(size)) => w.skip(size)?,
            (_, None) => return Err(Error::Unexpected("elemento MKV senza dimensione")),
        }
    }
    Err(Error::Unexpected("nessun elenco delle tracce nel file MKV"))
}

/// Elementi diretti di un blocco già in memoria.
fn children(mut buf: &[u8]) -> Result<Vec<(u32, &[u8])>, Error> {
    let mut out = Vec::new();
    while !buf.is_empty() {
        let (id, size, _) = element(&mut buf)?;
        let size = size
            .and_then(|s| usize::try_from(s).ok())
            .filter(|s| *s <= buf.len())
            .ok_or(Error::Unexpected("elenco delle tracce MKV danneggiato"))?;
        let (body, rest) = buf.split_at(size);
        out.push((id, body));
        buf = rest;
    }
    Ok(out)
}

fn parse_tracks(buf: &[u8]) -> Result<Vec<MkvTrack>, Error> {
    let uint = |b: &[u8]| b.iter().fold(0u64, |v, x| v << 8 | u64::from(*x));
    let mut out = Vec::new();
    for (_, entry) in children(buf)?.iter().filter(|(id, _)| *id == TRACK_ENTRY) {
        let fields = children(entry)?;
        let get = |id| fields.iter().find(|(i, _)| *i == id).map(|(_, b)| uint(b));
        out.push(MkvTrack {
            number: get(TRACK_NUMBER).ok_or(Error::Unexpected("traccia MKV senza numero"))?,
            kind: match get(TRACK_TYPE) {
                Some(1) => MkvTrackType::Video,
                Some(2) => MkvTrackType::Audio,
                Some(17) => MkvTrackType::Subtitle,
                _ => MkvTrackType::Other,
            },
        });
    }
    Ok(out)
}

/// Byte occupati da ogni traccia, contati leggendo le intestazioni dei blocchi.
pub fn scan_sizes(path: &Path, progress: &Progress) -> Result<BTreeMap<u64, u64>, Error> {
    let mut w = Walker::open(path)?;
    progress.total.store(w.len, Ordering::Relaxed);
    let mut out = BTreeMap::new();
    while let Some((id, size)) = w.next()? {
        match (id, size) {
            // Si entra nei contenitori continuando a leggere: il loro contenuto
            // segue subito l'intestazione.
            (SEGMENT | CLUSTER | BLOCK_GROUP, _) => {}
            (BLOCK | SIMPLE_BLOCK, Some(size)) => {
                let (track, n) = match vint(&mut w.file, 8, false) {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e.into()),
                };
                w.pos += n as u64;
                let rest = size.saturating_sub(n as u64);
                // Dopo il numero di traccia ci sono 2 byte di tempo e 1 di opzioni.
                *out.entry(track).or_default() += rest.saturating_sub(3);
                w.skip(rest)?;
            }
            (_, Some(size)) => w.skip(size)?,
            (_, None) => return Err(Error::Unexpected("elemento MKV senza dimensione")),
        }
        progress.done.store(w.pos.min(w.len), Ordering::Relaxed);
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let mut v: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        v.extend((0x1000_0000 | body.len() as u32).to_be_bytes());
        v.extend(body);
        v
    }

    fn track(number: u8, kind: u8) -> Vec<u8> {
        el(
            TRACK_ENTRY,
            &[el(TRACK_NUMBER, &[number]), el(TRACK_TYPE, &[kind])].concat(),
        )
    }

    fn block(track: u8, len: usize) -> Vec<u8> {
        let mut b = vec![0x80 | track, 0, 0, 0];
        b.resize(4 + len, 0xAA);
        b
    }

    fn temp(name: &str, data: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("bdking-mkv-{name}-{}", std::process::id()));
        std::fs::write(&p, data).unwrap();
        p
    }

    fn sample() -> Vec<u8> {
        let tracks = [track(1, 1), track(5, 2), track(7, 17)].concat();
        let c1 = [
            el(0xE7, &[0]),
            el(SIMPLE_BLOCK, &block(1, 1000)),
            el(SIMPLE_BLOCK, &block(5, 100)),
        ]
        .concat();
        let c2 = [
            el(
                BLOCK_GROUP,
                &[el(BLOCK, &block(7, 30)), el(0x9B, &[9])].concat(),
            ),
            el(SIMPLE_BLOCK, &block(1, 500)),
        ]
        .concat();
        let mut out = el(EBML, &[0x42, 0x86, 0x81, 1]);
        // Segmento e secondo cluster senza dimensione, come nelle registrazioni dal vivo.
        out.extend(SEGMENT.to_be_bytes());
        out.extend([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        out.extend(el(TRACKS, &tracks));
        out.extend(el(CLUSTER, &c1));
        out.extend(CLUSTER.to_be_bytes());
        out.push(0xff);
        out.extend(c2);
        out
    }

    #[test]
    fn reads_track_numbers_and_sizes() {
        let p = temp("ok", &sample());
        let tracks = read_tracks(&p).unwrap();
        assert_eq!(
            tracks.iter().map(|t| t.number).collect::<Vec<_>>(),
            [1, 5, 7]
        );
        assert_eq!(tracks[2].kind, MkvTrackType::Subtitle);
        let sizes = scan_sizes(&p, &Progress::default()).unwrap();
        assert_eq!(sizes, BTreeMap::from([(1, 1500), (5, 100), (7, 30)]));
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn truncated_or_foreign_files_do_not_panic() {
        let data = sample();
        for n in 0..data.len() {
            let p = temp("cut", &data[..n]);
            let _ = read_tracks(&p);
            let _ = scan_sizes(&p, &Progress::default());
            std::fs::remove_file(p).unwrap();
        }
        let p = temp("txt", b"non sono un MKV");
        assert!(read_tracks(&p).is_err());
        std::fs::remove_file(p).unwrap();
    }
}
