//! Misura dello spazio occupato da ogni traccia (PID) nei file `.m2ts`.
//!
//! Un file M2TS è una sequenza di pacchetti da 192 byte: 4 byte di intestazione
//! (timestamp di arrivo) più un pacchetto MPEG-TS da 188 byte che inizia con 0x47.
//! Contando i pacchetti per PID si sa quanto pesa ogni traccia, e quindi quanto
//! si risparmia togliendola, senza decodificare nulla.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::Error;

pub const PACKET: usize = 192;
const SYNC_OFFSET: usize = 4;
/// Blocco letto in un colpo solo: 5461 pacchetti, circa 1 MB.
const CHUNK_PACKETS: usize = 5461;
const CHUNK: usize = CHUNK_PACKETS * PACKET;

/// Quanti byte del file spettano a ciascun PID (pacchetti × 192).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PidSizes {
    pub bytes: BTreeMap<u16, u64>,
    /// Byte del file effettivamente letti (uguale alla dimensione nell'analisi completa).
    pub scanned: u64,
    /// Dimensione del file su disco.
    pub file_size: u64,
}

impl PidSizes {
    pub fn get(&self, pid: u16) -> u64 {
        self.bytes.get(&pid).copied().unwrap_or(0)
    }

    pub fn total(&self) -> u64 {
        self.bytes.values().sum()
    }

    /// Aggiunge `other` moltiplicato per `factor` (la parte di clip usata).
    pub fn merge_scaled(&mut self, other: &PidSizes, factor: f64) {
        for (pid, b) in &other.bytes {
            *self.bytes.entry(*pid).or_default() += (*b as f64 * factor).round() as u64;
        }
        self.scanned += other.scanned;
        self.file_size += (other.file_size as f64 * factor).round() as u64;
    }

    pub fn merge(&mut self, other: &PidSizes) {
        for (pid, b) in &other.bytes {
            *self.bytes.entry(*pid).or_default() += b;
        }
        self.scanned += other.scanned;
        self.file_size += other.file_size;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    /// Legge tutto il file: preciso, ma su un BD-100 richiede minuti.
    Full,
    /// Legge `samples` blocchi da 1 MB distribuiti nel file e proietta sul totale.
    /// Con 400 campioni l'errore tipico è sotto l'1%, in pochi secondi.
    Sampled { samples: u32 },
}

/// Avanzamento condiviso con l'interfaccia.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

/// Conta i pacchetti di un blocco di dati allineato a 192 byte.
pub fn count_packets(buf: &[u8], into: &mut BTreeMap<u16, u64>) {
    for pkt in buf.as_chunks::<PACKET>().0 {
        if pkt[SYNC_OFFSET] != 0x47 {
            continue;
        }
        let pid = (u16::from(pkt[SYNC_OFFSET + 1] & 0x1f) << 8) | u16::from(pkt[SYNC_OFFSET + 2]);
        *into.entry(pid).or_default() += PACKET as u64;
    }
}

pub fn scan_file(path: &Path, mode: ScanMode, progress: &Progress) -> Result<PidSizes, Error> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut buf = vec![0u8; CHUNK];
    let mut counts = BTreeMap::new();
    let mut scanned = 0u64;

    let offsets: Vec<u64> = match mode {
        ScanMode::Full => (0..file_size.div_ceil(CHUNK as u64))
            .map(|i| i * CHUNK as u64)
            .collect(),
        ScanMode::Sampled { samples } => {
            let blocks = file_size / CHUNK as u64;
            if blocks <= u64::from(samples) {
                (0..file_size.div_ceil(CHUNK as u64))
                    .map(|i| i * CHUNK as u64)
                    .collect()
            } else {
                let step = blocks / u64::from(samples);
                (0..u64::from(samples))
                    .map(|i| i * step * CHUNK as u64)
                    .collect()
            }
        }
    };

    for off in offsets {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        file.seek(SeekFrom::Start(off))?;
        let n = read_full(&mut file, &mut buf)?;
        let n = n - n % PACKET;
        count_packets(&buf[..n], &mut counts);
        scanned += n as u64;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
    }

    // Nel campionamento proiettiamo le proporzioni sulla dimensione reale.
    if scanned > 0 && scanned < file_size {
        let factor = file_size as f64 / scanned as f64;
        for v in counts.values_mut() {
            *v = (*v as f64 * factor).round() as u64;
        }
    }
    Ok(PidSizes {
        bytes: counts,
        scanned,
        file_size,
    })
}

/// Byte che `scan_file` leggerà, per impostare la barra di avanzamento.
pub fn planned_read(file_size: u64, mode: ScanMode) -> u64 {
    match mode {
        ScanMode::Full => file_size,
        ScanMode::Sampled { samples } => file_size.min(u64::from(samples) * CHUNK as u64),
    }
}

fn read_full(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16) -> [u8; PACKET] {
        let mut p = [0u8; PACKET];
        p[4] = 0x47;
        p[5] = ((pid >> 8) as u8) & 0x1f;
        p[6] = pid as u8;
        p
    }

    fn write_sample(path: &Path, pattern: &[(u16, usize)], repeat: usize) {
        let mut data = Vec::new();
        for _ in 0..repeat {
            for &(pid, n) in pattern {
                for _ in 0..n {
                    data.extend_from_slice(&packet(pid));
                }
            }
        }
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn full_scan_counts_exactly() {
        let path = std::env::temp_dir().join(format!("bdking-ts-full-{}.m2ts", std::process::id()));
        write_sample(&path, &[(0x1011, 8), (0x1100, 1), (0x1101, 1)], 1000);
        let s = scan_file(&path, ScanMode::Full, &Progress::default()).unwrap();
        assert_eq!(s.get(0x1011), 8000 * 192);
        assert_eq!(s.get(0x1100), 1000 * 192);
        assert_eq!(s.total(), s.file_size);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sampled_scan_is_close_to_full() {
        let path =
            std::env::temp_dir().join(format!("bdking-ts-sample-{}.m2ts", std::process::id()));
        // ~40 MB con proporzioni 80/12/8.
        write_sample(&path, &[(0x1011, 20), (0x1100, 3), (0x1200, 2)], 8500);
        let full = scan_file(&path, ScanMode::Full, &Progress::default()).unwrap();
        let sampled = scan_file(
            &path,
            ScanMode::Sampled { samples: 10 },
            &Progress::default(),
        )
        .unwrap();
        assert!(sampled.scanned < full.scanned);
        for pid in [0x1011, 0x1100, 0x1200] {
            let (a, b) = (full.get(pid) as f64, sampled.get(pid) as f64);
            assert!((a - b).abs() / a < 0.02, "pid {pid:#x}: {a} vs {b}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancel_stops_the_scan() {
        let path =
            std::env::temp_dir().join(format!("bdking-ts-cancel-{}.m2ts", std::process::id()));
        write_sample(&path, &[(0x1011, 1)], 100);
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            scan_file(&path, ScanMode::Full, &p),
            Err(Error::Cancelled)
        ));
        std::fs::remove_file(path).unwrap();
    }
}
