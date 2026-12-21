//! Costruzione di playlist MPLS di prova.
#![allow(dead_code)]

pub fn stream(pid: u16, coding_type: u8, lang: Option<&str>) -> Vec<u8> {
    let mut entry = vec![1u8];
    entry.extend(pid.to_be_bytes());
    entry.resize(9, 0);
    let mut attr = vec![coding_type];
    if let Some(l) = lang {
        if (0x80..=0x86).contains(&coding_type) {
            attr.push(0x31); // formato + frequenza
        }
        attr.extend(l.as_bytes());
    } else {
        attr.push(0x61);
    }
    attr.resize(5, 0);
    let mut out = vec![entry.len() as u8];
    out.extend(entry);
    out.push(attr.len() as u8);
    out.extend(attr);
    out
}

pub fn play_item(clip: &str, in_t: u32, out_t: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(clip.as_bytes());
    b.extend(b"M2TS");
    b.extend(0x0001u16.to_be_bytes()); // connection_condition 1
    b.push(0);
    b.extend(in_t.to_be_bytes());
    b.extend(out_t.to_be_bytes());
    b.extend([0u8; 8 + 1 + 1 + 2]);

    let mut streams = Vec::new();
    streams.extend(stream(0x1011, 0x1b, None));
    streams.extend(stream(0x1100, 0x86, Some("eng")));
    streams.extend(stream(0x1101, 0x81, Some("ita")));
    streams.extend(stream(0x1200, 0x90, Some("ita")));
    let mut stn = Vec::new();
    stn.extend([0u8; 2]);
    stn.extend([1, 2, 1, 0, 0, 0, 0]);
    stn.extend([0u8; 5]);
    stn.extend(streams);
    b.extend((stn.len() as u16).to_be_bytes());
    b.extend(stn);

    let mut out = (b.len() as u16).to_be_bytes().to_vec();
    out.extend(b);
    out
}

pub fn build_mpls(items: &[(&str, u32, u32)], chapters: &[u32]) -> Vec<u8> {
    let mut playlist = Vec::new();
    playlist.extend([0u8; 2]);
    playlist.extend((items.len() as u16).to_be_bytes());
    playlist.extend(0u16.to_be_bytes());
    for (clip, i, o) in items {
        playlist.extend(play_item(clip, *i, *o));
    }

    let mut marks = Vec::new();
    marks.extend((chapters.len() as u16).to_be_bytes());
    for t in chapters {
        marks.push(0);
        marks.push(1);
        marks.extend(0u16.to_be_bytes());
        marks.extend(t.to_be_bytes());
        marks.extend([0xff, 0xff, 0, 0, 0, 0]);
    }

    let playlist_start = 40u32;
    let mark_start = playlist_start + 4 + playlist.len() as u32;
    let mut out = Vec::new();
    out.extend(b"MPLS0200");
    out.extend(playlist_start.to_be_bytes());
    out.extend(mark_start.to_be_bytes());
    out.resize(40, 0);
    out.extend((playlist.len() as u32).to_be_bytes());
    out.extend(playlist);
    out.extend((marks.len() as u32).to_be_bytes());
    out.extend(marks);
    out
}

/// File CLPI minimo con una sola sequenza STC da `start` a `end` (45 kHz).
pub fn build_clpi(start: u32, end: u32) -> Vec<u8> {
    let seq_start = 60u32;
    let mut seq = Vec::new();
    seq.push(0); // riservato
    seq.push(1); // una sequenza ATC
    seq.extend(0u32.to_be_bytes()); // SPN_ATC_start
    seq.push(1); // una sequenza STC
    seq.push(0); // offset_STC_id
    seq.extend(0x1001u16.to_be_bytes()); // PCR_PID
    seq.extend(0u32.to_be_bytes()); // SPN_STC_start
    seq.extend(start.to_be_bytes());
    seq.extend(end.to_be_bytes());
    let prog_start = seq_start + 4 + seq.len() as u32;
    let mut out = Vec::new();
    out.extend(b"HDMV0200");
    out.extend(seq_start.to_be_bytes());
    out.extend(prog_start.to_be_bytes());
    out.resize(40, 0);
    // ClipInfo: lunghezza, riservati, tipo, applicazione, flag, rate, pacchetti.
    out.extend(16u32.to_be_bytes());
    out.extend([0u8; 2]);
    out.extend([1, 1]);
    out.extend([0u8; 4]);
    out.extend(0u32.to_be_bytes());
    out.extend(0u32.to_be_bytes());
    out.resize(seq_start as usize, 0);
    out.extend((seq.len() as u32).to_be_bytes());
    out.extend(seq);
    // ProgramInfo vuota.
    out.extend(2u32.to_be_bytes());
    out.extend([0u8, 0u8]);
    out
}
