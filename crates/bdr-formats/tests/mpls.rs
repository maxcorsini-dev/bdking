//! Test su playlist MPLS costruite a mano secondo la struttura del formato.
//! Quando avremo file reali dalla fase 0 li aggiungeremo in `tests/samples/`.

use bdr_formats::mpls::Playlist;
use bdr_formats::Codec;

fn stream(pid: u16, coding_type: u8, lang: Option<&str>) -> Vec<u8> {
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

fn play_item(clip: &str, in_t: u32, out_t: u32) -> Vec<u8> {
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

fn build_mpls(items: &[(&str, u32, u32)], chapters: &[u32]) -> Vec<u8> {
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

#[test]
fn parses_items_streams_and_chapters() {
    let two_hours = 2 * 3600 * 45_000;
    let data = build_mpls(
        &[("00001", 0, two_hours / 2), ("00002", 0, two_hours / 2)],
        &[0, 900 * 45_000, 1800 * 45_000],
    );
    let pl = Playlist::parse(&data).expect("parse");

    assert_eq!(pl.version, "0200");
    assert_eq!(pl.items.len(), 2);
    assert_eq!(pl.items[0].clip, "00001");
    assert_eq!(pl.items[1].clip, "00002");
    assert_eq!(pl.items[0].connection_condition, 1);
    assert!((pl.duration_secs() - 7200.0).abs() < 1e-6);
    assert_eq!(pl.chapters(), 3);

    let s = pl.streams().unwrap();
    assert_eq!(s.video.len(), 1);
    assert_eq!(s.video[0].codec, Codec::Avc);
    assert_eq!(s.video[0].pid, Some(0x1011));
    assert_eq!(s.audio.len(), 2);
    assert_eq!(s.audio[0].codec, Codec::DtsHdMa);
    assert_eq!(s.audio[0].language.as_deref(), Some("eng"));
    assert!(s.audio[0].codec.is_hd_audio());
    assert_eq!(s.audio[1].codec, Codec::Ac3);
    assert_eq!(s.audio[1].language.as_deref(), Some("ita"));
    assert_eq!(s.subtitles.len(), 1);
    assert_eq!(s.subtitles[0].language.as_deref(), Some("ita"));
}

#[test]
fn rejects_wrong_magic() {
    let mut data = build_mpls(&[("00001", 0, 45_000)], &[]);
    data[0] = b'X';
    assert!(Playlist::parse(&data).is_err());
}

#[test]
fn truncated_file_is_an_error_not_a_panic() {
    let data = build_mpls(&[("00001", 0, 45_000)], &[0]);
    for cut in 0..data.len() {
        let _ = Playlist::parse(&data[..cut]);
    }
}
