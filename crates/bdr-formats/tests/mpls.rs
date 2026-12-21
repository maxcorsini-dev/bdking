//! Test su playlist MPLS costruite a mano secondo la struttura del formato.
//! Quando avremo file reali dalla fase 0 li aggiungeremo in `tests/samples/`.

use bdr_formats::mpls::Playlist;
use bdr_formats::Codec;

mod common;
use common::build_mpls;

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
    assert_eq!(pl.chapter_times_secs(), vec![0.0, 900.0, 1800.0]);

    let s = pl.streams().unwrap();
    assert_eq!(s.video.len(), 1);
    assert_eq!(s.video[0].codec, Codec::Avc);
    assert_eq!(s.video[0].pid, Some(0x1011));
    assert_eq!(s.video[0].video_format, Some(6));
    assert_eq!(
        bdr_formats::frame_rate_str(s.video[0].frame_rate.unwrap()),
        Some("23.976")
    );
    assert!(!s.video[0].is_uhd());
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
