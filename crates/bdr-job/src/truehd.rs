//! Dolby TrueHD per il Blu-ray.
//!
//! Sul disco una traccia TrueHD contiene anche una versione Dolby Digital, per i
//! lettori che non leggono il TrueHD. Negli MKV quella parte non c'è, e senza
//! tsMuxeR non riconosce la traccia: resta allo 0% senza scrivere nulla. Qui le
//! due versioni si uniscono come sui dischi originali.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Frazione di secondo coperta da un'unità TrueHD: 1/1200.
const UNITS_PER_SEC: u64 = 1200;
/// Fotogrammi Dolby Digital a 48 kHz: 31,25 al secondo, cioè 125 ogni 4 secondi.
const FRAMES_PER_4_SECS: u64 = 125;

/// Velocità della parte Dolby Digital, come sui dischi originali.
pub fn core_kbps(channels: u32) -> u32 {
    if channels <= 2 {
        192
    } else {
        640
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrueHdJoin {
    pub truehd: PathBuf,
    /// La stessa traccia in Dolby Digital a 48 kHz.
    pub core: PathBuf,
    pub core_kbps: u32,
    pub out: PathBuf,
}

impl TrueHdJoin {
    /// Scrive la traccia completa e cancella le due parti.
    pub fn apply(&self, cancelled: impl Fn() -> bool) -> io::Result<()> {
        let open = |p: &Path| Ok::<_, io::Error>(BufReader::with_capacity(1 << 20, File::open(p)?));
        let mut out = BufWriter::with_capacity(1 << 20, File::create(&self.out)?);
        interleave(
            open(&self.truehd)?,
            open(&self.core)?,
            self.core_kbps,
            &mut out,
            cancelled,
        )?;
        out.flush()?;
        for f in [&self.truehd, &self.core] {
            let _ = std::fs::remove_file(f);
        }
        Ok(())
    }
}

/// Riempie `buf`, oppure restituisce `false` se il file è finito.
fn read_whole(r: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    match r.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Ogni fotogramma Dolby Digital precede le unità TrueHD dello stesso istante.
fn interleave(
    mut truehd: impl Read,
    mut core: impl Read,
    core_kbps: u32,
    out: &mut impl Write,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    // A 48 kHz un fotogramma dura 32 ms.
    let mut frame = vec![0; core_kbps as usize * 4];
    let (mut units, mut frames) = (0u64, 0u64);
    let mut core_left = true;
    let mut unit = [0u8; 0x2000];
    while read_whole(&mut truehd, &mut unit[..2])? {
        // I 12 bit bassi sono la lunghezza dell'unità, in parole da 2 byte.
        let len = usize::from(u16::from_be_bytes([unit[0], unit[1]]) & 0xfff) * 2;
        if len < 4 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "traccia TrueHD danneggiata",
            ));
        }
        if !read_whole(&mut truehd, &mut unit[2..len])? {
            break;
        }
        if core_left && units * FRAMES_PER_4_SECS >= frames * UNITS_PER_SEC * 4 {
            core_left = read_whole(&mut core, &mut frame)?;
            if core_left {
                if !frame.starts_with(&[0x0b, 0x77]) {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "parte Dolby Digital danneggiata",
                    ));
                }
                out.write_all(&frame)?;
                frames += 1;
            }
        }
        out.write_all(&unit[..len])?;
        units += 1;
        if units % 10_000 == 0 && cancelled() {
            return Err(ErrorKind::Interrupted.into());
        }
    }
    if frames == 0 {
        return Err(io::Error::new(ErrorKind::InvalidData, "traccia vuota"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_core_frame_every_32_ms() {
        // Unità da 8 byte: 4 parole.
        let unit = [0xf0, 4, 1, 1, 1, 1, 1, 1];
        let mut frame = vec![0u8; 768];
        frame[..2].copy_from_slice(&[0x0b, 0x77]);
        let mut out = Vec::new();
        // Un secondo: 1200 unità e 32 fotogrammi (l'ultimo esce dal secondo).
        interleave(
            &unit.repeat(1200)[..],
            &frame.repeat(32)[..],
            192,
            &mut out,
            || false,
        )
        .unwrap();
        assert_eq!(out.len(), 1200 * 8 + 32 * 768);
        // Il secondo fotogramma arriva dopo 39 unità (38,4 arrotondato in su).
        let second = 768 + 39 * 8;
        assert_eq!(out[..2], [0x0b, 0x77]);
        assert_eq!(out[second..second + 2], [0x0b, 0x77]);
        assert_eq!(out[second - 8..second], unit);
    }

    #[test]
    fn damaged_track_is_an_error() {
        let r = interleave(
            &[0u8; 64][..],
            &[0u8; 768][..],
            192,
            &mut Vec::new(),
            || false,
        );
        assert!(r.is_err());
    }
}
