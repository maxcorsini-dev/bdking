//! Toglie tracce da un file `.m2ts` senza rimontarlo.
//!
//! I pacchetti dei PID tolti vengono saltati, tutti gli altri restano identici e
//! nello stesso ordine, con il loro tempo di arrivo: è il modo più sicuro per
//! alleggerire un clip senza toccare video, menu e sincronismo. Il chiamante deve
//! poi aggiornare il CLPI, perché le posizioni dei pacchetti (SPN) cambiano.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read, Write};

use crate::ts::PACKET;
use crate::Error;

/// Un'unità allineata dei Blu-ray: 32 pacchetti, 6144 byte. I file `.m2ts` sono
/// sempre lunghi un numero intero di unità.
pub const ALIGNED_PACKETS: u32 = 32;
const CHUNK: usize = 8192 * PACKET;
/// Oltre questo limite una PMT incompleta non può essere buona.
const MAX_PENDING: usize = 64 * 1024 * 1024;
const SYNC: usize = 4;

#[derive(Debug, Clone, Default)]
pub struct FilterSpec {
    /// PID i cui pacchetti vengono saltati.
    pub drop: BTreeSet<u16>,
    /// PID da togliere anche dalla PMT.
    pub undeclare: BTreeSet<u16>,
    /// Posizioni (in pacchetti) da tradurre nel file nuovo, in ordine crescente.
    pub spns: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filtered {
    pub packets_in: u32,
    /// Pacchetti scritti, riempimento finale compreso.
    pub packets_out: u32,
    /// Per ogni elemento di `spns`: nuova posizione e PID del pacchetto originale.
    pub mapped: Vec<(u32, Option<u16>)>,
}

impl Filtered {
    /// Nuova posizione di un pacchetto elencato in `spec.spns`.
    pub fn map(&self, spec: &FilterSpec, spn: u32) -> Result<u32, Error> {
        spec.spns
            .binary_search(&spn)
            .map(|i| self.mapped[i].0)
            .map_err(|_| Error::Unexpected("posizione non richiesta al filtro"))
    }
}

fn pid_of(pkt: &[u8]) -> u16 {
    (u16::from(pkt[SYNC + 1] & 0x1f) << 8) | u16::from(pkt[SYNC + 2])
}

/// Controlla che un pacchetto sia in chiaro.
pub fn is_clear(pkt: &[u8]) -> bool {
    pkt[SYNC] == 0x47 && pkt[SYNC + 3] & 0xc0 == 0
}

/// Controlla la prima unità di un file: nei dischi protetti solo il primo
/// pacchetto di ogni unità è leggibile.
pub fn check_clear(first_unit: &[u8]) -> Result<(), Error> {
    match first_unit
        .as_chunks::<PACKET>()
        .0
        .iter()
        .position(|p| !is_clear(p))
    {
        Some(i) => Err(Error::NotClear {
            offset: (i * PACKET) as u64,
        }),
        None => Ok(()),
    }
}

/// Inizio del contenuto utile di un pacchetto da 192 byte.
fn payload_start(pkt: &[u8]) -> Option<usize> {
    let afc = (pkt[SYNC + 3] >> 4) & 3;
    let start = match afc {
        1 => SYNC + 4,
        3 => SYNC + 5 + usize::from(pkt[SYNC + 4]),
        _ => return None,
    };
    (start < PACKET).then_some(start)
}

/// CRC-32 delle tabelle MPEG-2.
pub fn crc32_mpeg(data: &[u8]) -> u32 {
    data.iter().fold(0xffff_ffff, |mut crc, b| {
        crc ^= u32::from(*b) << 24;
        for _ in 0..8 {
            crc = (crc << 1)
                ^ if crc & 0x8000_0000 != 0 {
                    0x04c1_1db7
                } else {
                    0
                };
        }
        crc
    })
}

/// PID della PMT dichiarato nella PAT.
fn pmt_pid(pkt: &[u8]) -> Option<u16> {
    if pkt[SYNC + 1] & 0x40 == 0 {
        return None;
    }
    let p = &pkt[payload_start(pkt)?..];
    let s = p.get(1 + usize::from(p[0])..)?;
    if s.len() < 12 || s[0] != 0 {
        return None;
    }
    let len = (usize::from(s[1] & 0x0f) << 8) | usize::from(s[2]);
    s.get(8..(3 + len).checked_sub(4)?)?
        .as_chunks::<4>()
        .0
        .iter()
        .find(|e| e[0] != 0 || e[1] != 0)
        .map(|e| (u16::from(e[2] & 0x1f) << 8) | u16::from(e[3]))
}

/// PMT senza i flussi indicati, con lunghezza e CRC ricalcolati.
fn strip_pmt(s: &[u8], undeclare: &BTreeSet<u16>, drop: &BTreeSet<u16>) -> Result<Vec<u8>, Error> {
    const BAD: Error = Error::Unexpected("PMT non valida");
    if s.len() < 16 || s[0] != 2 {
        return Err(BAD);
    }
    let pcr = (u16::from(s[8] & 0x1f) << 8) | u16::from(s[9]);
    if drop.contains(&pcr) {
        return Err(Error::Unexpected(
            "la traccia da togliere trasporta l'orologio del flusso",
        ));
    }
    let end = s.len() - 4;
    let mut at = 12 + ((usize::from(s[10] & 0x0f) << 8) | usize::from(s[11]));
    let mut out = s.get(..at).ok_or(BAD)?.to_vec();
    while at < end {
        let e = s.get(at..at + 5).ok_or(BAD)?;
        let len = 5 + ((usize::from(e[3] & 0x0f) << 8) | usize::from(e[4]));
        let pid = (u16::from(e[1] & 0x1f) << 8) | u16::from(e[2]);
        if at + len > end {
            return Err(BAD);
        }
        if !undeclare.contains(&pid) {
            out.extend_from_slice(&s[at..at + len]);
        }
        at += len;
    }
    let len = out.len() + 4 - 3;
    out[1] = (out[1] & 0xf0) | (len >> 8) as u8;
    out[2] = len as u8;
    let crc = crc32_mpeg(&out);
    out.extend(crc.to_be_bytes());
    Ok(out)
}

/// PMT in corso di lettura: può occupare più pacchetti, alternati ad altri.
struct PendingPmt {
    section: Vec<u8>,
    /// Intervalli di `out` occupati dalla tabella.
    slots: Vec<std::ops::Range<usize>>,
}

impl PendingPmt {
    fn complete(&self) -> Option<usize> {
        let s = &self.section;
        let need = 3 + ((usize::from(*s.get(1)? & 0x0f) << 8) | usize::from(*s.get(2)?));
        (s.len() >= need).then_some(need)
    }

    fn write(self, need: usize, spec: &FilterSpec, out: &mut [u8]) -> Result<(), Error> {
        let mut new = strip_pmt(&self.section[..need], &spec.undeclare, &spec.drop)?.into_iter();
        for slot in self.slots {
            for b in &mut out[slot] {
                *b = new.next().unwrap_or(0xff);
            }
        }
        Ok(())
    }
}

/// Copia `input` in `output` saltando le tracce indicate. `progress` riceve i byte
/// letti e restituisce `false` per annullare.
pub fn filter_m2ts(
    input: &mut impl Read,
    output: &mut impl Write,
    spec: &FilterSpec,
    mut progress: impl FnMut(u64) -> bool,
) -> Result<Filtered, Error> {
    let mut drop = vec![false; 0x2000];
    for p in &spec.drop {
        drop[usize::from(p & 0x1fff)] = true;
    }
    let mut buf = vec![0u8; CHUNK];
    let mut out: Vec<u8> = Vec::with_capacity(CHUNK * 2);
    let mut res = Filtered::default();
    let mut pmt: Option<u16> = None;
    let mut pending: Option<PendingPmt> = None;
    let mut last_header = [0u8; 4];

    loop {
        let n = read_full(input, &mut buf)?;
        if n % PACKET != 0 {
            return Err(Error::Unexpected("file .m2ts troncato"));
        }
        for pkt in buf[..n].as_chunks::<PACKET>().0 {
            if !is_clear(pkt) {
                return Err(Error::NotClear {
                    offset: u64::from(res.packets_in) * PACKET as u64,
                });
            }
            let pid = pid_of(pkt);
            while spec.spns.get(res.mapped.len()) == Some(&res.packets_in) {
                res.mapped.push((res.packets_out, Some(pid)));
            }
            res.packets_in += 1;
            if drop[usize::from(pid)] {
                continue;
            }
            let at = out.len();
            out.extend_from_slice(pkt);
            res.packets_out += 1;
            last_header.copy_from_slice(&pkt[..4]);
            if pid == 0 {
                pmt = pmt_pid(pkt).or(pmt);
            } else if Some(pid) == pmt && !spec.undeclare.is_empty() {
                let Some(mut start) = payload_start(pkt) else {
                    continue;
                };
                if pkt[SYNC + 1] & 0x40 != 0 {
                    start += 1 + usize::from(pkt[start]);
                    pending = Some(PendingPmt {
                        section: Vec::new(),
                        slots: Vec::new(),
                    });
                }
                if let Some(p) = &mut pending {
                    p.section
                        .extend_from_slice(pkt.get(start..).unwrap_or_default());
                    p.slots.push(at + start.min(PACKET)..at + PACKET);
                }
                if let Some(need) = pending.as_ref().and_then(PendingPmt::complete) {
                    if let Some(p) = pending.take() {
                        p.write(need, spec, &mut out)?;
                    }
                }
            }
        }
        if pending.is_none() {
            output.write_all(&out)?;
            out.clear();
        } else if out.len() > MAX_PENDING {
            return Err(Error::Unexpected("PMT incompleta"));
        }
        if !progress(n as u64) {
            return Err(Error::Cancelled);
        }
        if n < buf.len() {
            break;
        }
    }
    output.write_all(&out)?;
    while res.mapped.len() < spec.spns.len() {
        res.mapped.push((res.packets_out, None));
    }

    // Pacchetti nulli per arrivare a un numero intero di unità allineate.
    let mut header = u32::from_be_bytes(last_header);
    while res.packets_out % ALIGNED_PACKETS != 0 {
        // I 30 bit bassi sono il tempo di arrivo a 27 MHz.
        header = (header & 0xc000_0000) | ((header & 0x3fff_ffff).wrapping_add(1000) & 0x3fff_ffff);
        let mut null = [0xffu8; PACKET];
        null[..4].copy_from_slice(&header.to_be_bytes());
        null[4..8].copy_from_slice(&[0x47, 0x1f, 0xff, 0x10]);
        output.write_all(&null)?;
        res.packets_out += 1;
    }
    Ok(res)
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, pusi: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0, 0, 0, 0, 0x47, (pid >> 8) as u8, pid as u8, 0x10];
        if pusi {
            p[5] |= 0x40;
        }
        p.extend(payload);
        p.resize(PACKET, 0xff);
        p
    }

    fn section(mut body: Vec<u8>) -> Vec<u8> {
        let len = body.len() + 1;
        body[1] = 0xb0 | (len >> 8) as u8;
        body[2] = len as u8;
        let crc = crc32_mpeg(&body);
        body.extend(crc.to_be_bytes());
        body
    }

    /// PMT con un video, due audio e abbastanza sottotitoli da occupare 2 pacchetti.
    fn pmt() -> Vec<u8> {
        let mut b = vec![2, 0, 0, 0, 1, 0xc1, 0, 0, 0xf0, 0x01, 0xf0, 0];
        let mut pids = vec![(0x24u8, 0x1011u16), (0x83, 0x1100), (0x81, 0x1101)];
        pids.extend((0..40).map(|i| (0x90, 0x1200 + i)));
        for (t, pid) in pids {
            b.extend([t, 0xe0 | (pid >> 8) as u8, pid as u8, 0xf0, 0]);
        }
        section(b)
    }

    #[test]
    fn drops_packets_fixes_pmt_across_packets_and_pads() {
        let pat = section(vec![0, 0, 0, 0, 1, 0xc1, 0, 0, 0, 1, 0xe1, 0]);
        let table = pmt();
        assert!(table.len() > 183);
        let mut data = packet(0, true, &[&[0], &pat[..]].concat());
        data.extend(packet(0x100, true, &[&[0], &table[..183]].concat()));
        data.extend(packet(0x1100, true, &[]));
        data.extend(packet(0x100, false, &table[183..]));
        for pid in [0x1011, 0x1100, 0x1101, 0x1011] {
            data.extend(packet(pid, true, &[]));
        }
        let spec = FilterSpec {
            drop: [0x1100].into(),
            undeclare: [0x1100].into(),
            spns: vec![0, 4, 5, 7, 8],
        };
        let mut out = Vec::new();
        let r = filter_m2ts(&mut data.as_slice(), &mut out, &spec, |_| true).unwrap();
        assert_eq!((r.packets_in, r.packets_out), (8, 32));
        assert_eq!(
            r.mapped,
            [
                (0, Some(0)),
                (3, Some(0x1011)),
                (4, Some(0x1100)),
                (5, Some(0x1011)),
                (6, None)
            ]
        );
        let pk: Vec<&[u8]> = out.chunks(PACKET).collect();
        assert!(pk.iter().all(|p| pid_of(p) != 0x1100));
        assert_eq!(pid_of(pk[31]), 0x1fff);
        let joined = [&pk[1][9..], &pk[2][8..]].concat();
        let new = &joined[..table.len() - 5];
        assert_eq!(crc32_mpeg(new), 0);
        assert!(!new[12..new.len() - 4]
            .chunks(5)
            .any(|e| e[1..3] == [0xf1, 0x00]));
        assert!(joined[new.len()..].iter().all(|b| *b == 0xff));
    }

    #[test]
    fn refuses_scrambled_data() {
        let mut data = packet(0x1011, true, &[]);
        data.extend([0x5a; PACKET]);
        assert!(check_clear(&data).is_err());
        let r = filter_m2ts(
            &mut data.as_slice(),
            &mut Vec::new(),
            &FilterSpec::default(),
            |_| true,
        );
        assert!(matches!(r, Err(Error::NotClear { offset: 192 })));
    }
}
