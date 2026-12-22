//! Piccolo disco Blu-ray di prova costruito a mano, con CLPI e indice veri.
#![allow(dead_code)]

use std::path::Path;

pub const VIDEO: u16 = 0x1011;

/// (PID, tipo di codifica, lingua)
pub type Stream = (u16, u8, &'static str);

fn attrs(coding: u8, lang: &str) -> Vec<u8> {
    let mut a = vec![coding];
    match coding {
        0x80..=0x86 => {
            a.push(0x31);
            a.extend(lang.as_bytes());
        }
        0x90 => a.extend(lang.as_bytes()),
        _ => a.push(0x61),
    }
    a.resize(5, 0);
    a
}

fn with_len32(body: Vec<u8>) -> Vec<u8> {
    let mut v = (body.len() as u32).to_be_bytes().to_vec();
    v.extend(body);
    v
}

pub fn pid(p: &[u8]) -> u16 {
    (u16::from(p[5] & 0x1f) << 8) | u16::from(p[6])
}

/// PTS a 90 kHz se il pacchetto inizia un PES.
pub fn pts(p: &[u8]) -> Option<u64> {
    if p[5] & 0x40 == 0 {
        return None;
    }
    let at = if p[7] & 0x20 != 0 {
        9 + usize::from(p[8])
    } else {
        8
    };
    let h = p.get(at..at + 14)?;
    if h[..3] != [0, 0, 1] || h[7] & 0x80 == 0 {
        return None;
    }
    let b = |i: usize| u64::from(h[9 + i]);
    Some(((b(0) >> 1) & 7) << 30 | b(1) << 22 | (b(2) >> 1) << 15 | b(3) << 7 | b(4) >> 1)
}

/// Punti di accesso del video: pacchetti con `random_access_indicator`.
pub fn access_points(m2ts: &[u8]) -> Vec<(u32, u64)> {
    m2ts.chunks(192)
        .enumerate()
        .filter(|(_, p)| pid(p) == VIDEO && p[7] & 0x20 != 0 && p[8] > 0 && p[9] & 0x40 != 0)
        .filter_map(|(i, p)| Some((i as u32, pts(p)?)))
        .collect()
}

pub fn clpi(m2ts: &[u8], streams: &[Stream], in_t: u32, out_t: u32) -> Vec<u8> {
    let mut seq = vec![0, 1];
    seq.extend(0u32.to_be_bytes());
    seq.extend([1, 0]);
    seq.extend(VIDEO.to_be_bytes());
    seq.extend(0u32.to_be_bytes());
    seq.extend(in_t.to_be_bytes());
    seq.extend(out_t.to_be_bytes());

    let mut prog = vec![0, 1];
    prog.extend(0u32.to_be_bytes());
    prog.extend(0x100u16.to_be_bytes());
    prog.extend([streams.len() as u8, 0]);
    for (pid, coding, lang) in streams {
        let mut a = attrs(*coding, lang);
        a.resize(21, 0);
        prog.extend(pid.to_be_bytes());
        prog.push(21);
        prog.extend(a);
    }

    let (mut coarse, mut fine, mut last) = (Vec::new(), Vec::new(), None);
    let points = access_points(m2ts);
    for (i, (spn, pts)) in points.iter().enumerate() {
        let c = (((pts >> 19) & 0x3fff) as u32, spn >> 17);
        if last != Some(c) {
            coarse.extend((((i as u32) << 14) | c.0).to_be_bytes());
            coarse.extend(spn.to_be_bytes());
            last = Some(c);
        }
        let f = (1 << 28) | ((((pts >> 9) & 0x7ff) as u32) << 17) | (spn & 0x1_ffff);
        fine.extend(f.to_be_bytes());
    }
    let mut cpi = vec![0, 1, 0, 1];
    cpi.extend(VIDEO.to_be_bytes());
    let bits = (1u64 << 34) | ((coarse.len() as u64 / 8) << 18) | points.len() as u64;
    cpi.extend(&bits.to_be_bytes()[2..]);
    cpi.extend(16u32.to_be_bytes());
    cpi.extend([0, 0]);
    cpi.extend((4 + coarse.len() as u32).to_be_bytes());
    cpi.extend(coarse);
    cpi.extend(fine);

    let mut out = b"HDMV0200".to_vec();
    out.resize(40, 0);
    let mut info = vec![0, 0, 1, 1, 0, 0, 0, 0];
    info.extend(6_000_000u32.to_be_bytes());
    info.extend((m2ts.len() as u32 / 192).to_be_bytes());
    info.resize(180, 0);
    out.extend(with_len32(info));
    for (field, s) in [
        (8, with_len32(seq)),
        (12, with_len32(prog)),
        (16, with_len32(cpi)),
        (20, vec![0, 0, 0, 0]),
    ] {
        out.resize(out.len().next_multiple_of(4), 0);
        let at = (out.len() as u32).to_be_bytes();
        out[field..field + 4].copy_from_slice(&at);
        out.extend(s);
    }
    out
}

pub fn mpls(items: &[(&str, u32, u32)], streams: &[Stream]) -> Vec<u8> {
    let of = |f: fn(u8) -> bool| streams.iter().filter(move |s| f(s.1));
    let mut body = vec![0, 0];
    body.extend((items.len() as u16).to_be_bytes());
    body.extend([0, 0]);
    for (clip, i, o) in items {
        let mut b = clip.as_bytes().to_vec();
        b.extend(b"M2TS");
        b.extend([0, 1, 0]);
        b.extend(i.to_be_bytes());
        b.extend(o.to_be_bytes());
        b.extend([0; 12]);
        let mut stn = vec![0, 0];
        let count = |f| of(f).count() as u8;
        stn.extend([
            count(|c| c < 0x80),
            count(|c| (0x80..0x90).contains(&c)),
            count(|c| c == 0x90),
        ]);
        stn.extend([0; 9]);
        for (pid, coding, lang) in streams {
            stn.extend([9, 1]);
            stn.extend(pid.to_be_bytes());
            stn.extend([0; 6]);
            stn.push(5);
            stn.extend(attrs(*coding, lang));
        }
        b.extend((stn.len() as u16).to_be_bytes());
        b.extend(stn);
        body.extend((b.len() as u16).to_be_bytes());
        body.extend(b);
    }
    let mut out = b"MPLS0200".to_vec();
    out.resize(40, 0);
    // AppInfoPlayList: riproduzione in sequenza.
    out.extend(with_len32(vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    let start = (out.len() as u32).to_be_bytes();
    out[8..12].copy_from_slice(&start);
    out.extend(with_len32(body));
    let mark = (out.len() as u32).to_be_bytes();
    out[12..16].copy_from_slice(&mark);
    let mut marks = (items.len() as u16).to_be_bytes().to_vec();
    for (n, (_, i, _)) in items.iter().enumerate() {
        marks.extend([0, 1]);
        marks.extend((n as u16).to_be_bytes());
        marks.extend(i.to_be_bytes());
        marks.extend([0xff, 0xff, 0, 0, 0, 0]);
    }
    out.extend(with_len32(marks));
    out
}

pub fn write(root: &Path, path: &str, data: &[u8]) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

/// Scrive un clip (flusso, CLPI e copia di riserva del CLPI).
pub fn write_clip(root: &Path, name: &str, m2ts: &[u8], streams: &[Stream]) -> (u32, u32) {
    let v: Vec<u64> = m2ts
        .chunks(192)
        .filter(|p| pid(p) == VIDEO)
        .filter_map(pts)
        .collect();
    let (a, b) = (v.iter().min().unwrap(), v.iter().max().unwrap());
    let (a, b) = ((a / 2) as u32, (b / 2) as u32 + 1877);
    write(root, &format!("BDMV/STREAM/{name}.m2ts"), m2ts);
    let c = clpi(m2ts, streams, a, b);
    write(root, &format!("BDMV/CLIPINF/{name}.clpi"), &c);
    write(root, &format!("BDMV/BACKUP/CLIPINF/{name}.clpi"), &c);
    (a, b)
}

pub fn write_playlist(root: &Path, name: &str, data: &[u8]) {
    write(root, &format!("BDMV/PLAYLIST/{name}.mpls"), data);
    write(root, &format!("BDMV/BACKUP/PLAYLIST/{name}.mpls"), data);
}

/// Indice di accesso letto da un CLPI: posizione e PTS (a 90 kHz, senza i 9 bit
/// bassi), con le formule di libbluray.
pub fn read_index(clpi: &[u8]) -> Vec<(u32, u64)> {
    let u32_at = |at: usize| u32::from_be_bytes(clpi[at..at + 4].try_into().unwrap());
    let map = u32_at(16) as usize + 6;
    let bits = u64::from(u32_at(map + 4)) << 16 | u64::from(u32_at(map + 8)) >> 16;
    let (n_coarse, n_fine) = ((bits >> 18 & 0xffff) as usize, (bits & 0x3ffff) as usize);
    let table = map + u32_at(map + 10) as usize;
    let fine = table + u32_at(table) as usize;
    let coarse: Vec<(usize, u64, u32)> = (0..n_coarse)
        .map(|i| {
            let v = u32_at(table + 4 + 8 * i);
            (
                (v >> 14) as usize,
                u64::from(v & 0x3fff),
                u32_at(table + 8 + 8 * i),
            )
        })
        .collect();
    (0..n_fine)
        .map(|i| {
            let c = coarse.iter().rfind(|c| c.0 <= i).unwrap();
            let v = u32_at(fine + 4 * i);
            (
                (c.2 & !0x1ffff) + (v & 0x1ffff),
                ((c.1 & !1) << 19) + (u64::from(v >> 17 & 0x7ff) << 9),
            )
        })
        .collect()
}
