//! Sottotitoli all'avvio del disco.
//!
//! Con l'opzione `default` tsMuxeR scrive in `MovieObject.bdmv` un comando
//! SetStream che imposta l'audio ma accende sempre anche i sottotitoli. Qui si
//! corregge quel comando, nella cartella del disco o dentro l'immagine ISO.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

const SECTOR: usize = 2048;
/// Il file sta in un paio di settori.
const OBJECT_BYTES: usize = 2 * SECTOR;
const CHUNK: usize = 2048 * SECTOR;
/// Nella ISO i file piccoli stanno all'inizio o in fondo, lontano dal film.
const ISO_EDGE: u64 = 256 << 20;
/// SetStream: audio 1, sottotitoli visibili senza indicare quali.
const WRITTEN_BY_TSMUXER: [u8; 8] = [0x51, 0xc0, 0x00, 0x01, 0x80, 0x01, 0x40, 0x00];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StartSubtitles {
    /// Il disco non ha sottotitoli.
    None,
    /// Ci sono, ma si accendono solo dal telecomando.
    Hidden,
    /// Si vede subito questa traccia (a partire da 1): i sottotitoli forzati.
    Shown(u16),
}

impl StartSubtitles {
    /// Bit 15: la traccia indicata vale. Bit 14: sottotitoli visibili.
    fn operand(self) -> [u8; 2] {
        match self {
            Self::None => 0,
            Self::Hidden => 0x8001,
            Self::Shown(n) => 0xc000 | (n & 0xfff),
        }
        .to_be_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StartupFix {
    /// Cartella del disco o file ISO.
    pub disc: PathBuf,
    pub subtitles: StartSubtitles,
}

impl StartupFix {
    /// Corregge tutte le copie del file e restituisce quante ne ha trovate.
    pub fn apply(&self) -> std::io::Result<usize> {
        if self.disc.is_dir() {
            let mut n = 0;
            for f in ["BDMV/MovieObject.bdmv", "BDMV/BACKUP/MovieObject.bdmv"] {
                let mut file = open(&self.disc.join(f))?;
                n += usize::from(self.fix_at(&mut file, 0)?);
            }
            return Ok(n);
        }
        let mut file = open(&self.disc)?;
        let len = file.seek(SeekFrom::End(0))?;
        let tail = len.saturating_sub(ISO_EDGE).max(ISO_EDGE) / SECTOR as u64 * SECTOR as u64;
        let mut found = Vec::new();
        for (start, end) in [(0, len.min(ISO_EDGE)), (tail, len)] {
            find_objects(&mut file, start, end, &mut found)?;
        }
        let mut n = 0;
        for at in found {
            n += usize::from(self.fix_at(&mut file, at)?);
        }
        Ok(n)
    }

    fn fix_at(&self, file: &mut File, at: u64) -> std::io::Result<bool> {
        let mut buf = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        Read::by_ref(file)
            .take(OBJECT_BYTES as u64)
            .read_to_end(&mut buf)?;
        let command = buf
            .windows(WRITTEN_BY_TSMUXER.len())
            .position(|w| w == WRITTEN_BY_TSMUXER);
        let Some(i) = command.filter(|_| buf.starts_with(b"MOBJ")) else {
            return Ok(false);
        };
        file.seek(SeekFrom::Start(at + i as u64 + 6))?;
        file.write_all(&self.subtitles.operand())?;
        Ok(true)
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

/// Settori tra `start` e `end` in cui comincia un `MovieObject.bdmv`.
fn find_objects(file: &mut File, start: u64, end: u64, out: &mut Vec<u64>) -> std::io::Result<()> {
    let mut at = start;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(CHUNK);
    while at < end {
        buf.clear();
        let n = Read::by_ref(file)
            .take((end - at).min(CHUNK as u64))
            .read_to_end(&mut buf)?;
        if n == 0 {
            break;
        }
        for (i, s) in buf.chunks(SECTOR).enumerate() {
            if s.starts_with(b"MOBJ0") {
                out.push(at + (i * SECTOR) as u64);
            }
        }
        at += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixes_every_copy_inside_an_iso() {
        let mut object = b"MOBJ0200".to_vec();
        object.resize(78, 0);
        object.extend(WRITTEN_BY_TSMUXER);
        object.resize(SECTOR, 0);
        let mut iso = vec![7u8; 5 * SECTOR];
        iso[SECTOR..2 * SECTOR].copy_from_slice(&object);
        iso[4 * SECTOR..].copy_from_slice(&object);
        let path = std::env::temp_dir().join(format!("bdking-avvio-{}.iso", std::process::id()));
        std::fs::write(&path, &iso).unwrap();
        let fix = StartupFix {
            disc: path.clone(),
            subtitles: StartSubtitles::Shown(2),
        };
        assert_eq!(fix.apply().unwrap(), 2);
        for at in [SECTOR, 4 * SECTOR] {
            iso[at + 84..at + 86].copy_from_slice(&[0xc0, 0x02]);
        }
        assert!(std::fs::read(&path).unwrap() == iso, "cambiati altri byte");
        assert_eq!(fix.apply().unwrap(), 0);
        std::fs::remove_file(path).unwrap();
    }
}
