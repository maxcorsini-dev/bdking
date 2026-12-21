//! Analisi di una cartella BDMV costruita a mano.

mod common;

use bdr_formats::disc::Disc;
use bdr_formats::ts::{Progress, ScanMode};

fn packet(pid: u16) -> [u8; 192] {
    let mut p = [0u8; 192];
    p[4] = 0x47;
    p[5] = ((pid >> 8) as u8) & 0x1f;
    p[6] = pid as u8;
    p
}

#[test]
fn analyze_measures_each_track_of_the_main_title() {
    let root = std::env::temp_dir().join(format!("bdking-disc-{}", std::process::id()));
    let bdmv = root.join("BDMV");
    std::fs::create_dir_all(bdmv.join("PLAYLIST")).unwrap();
    std::fs::create_dir_all(bdmv.join("STREAM")).unwrap();

    // Film da 2 ore su due clip, più un trailer da 2 minuti.
    let hour = 3600 * 45_000;
    std::fs::write(
        bdmv.join("PLAYLIST/00800.mpls"),
        common::build_mpls(&[("00001", 0, hour), ("00002", 0, hour)], &[0]),
    )
    .unwrap();
    std::fs::write(
        bdmv.join("PLAYLIST/00001.mpls"),
        common::build_mpls(&[("00009", 0, 120 * 45_000)], &[]),
    )
    .unwrap();

    for (clip, n) in [("00001", 300), ("00002", 200), ("00009", 10)] {
        let mut data = Vec::new();
        for _ in 0..n {
            for pid in [
                0x1011u16, 0x1011, 0x1011, 0x1011, 0x1100, 0x1101, 0x1200, 0x0000,
            ] {
                data.extend_from_slice(&packet(pid));
            }
        }
        std::fs::write(bdmv.join(format!("STREAM/{clip}.m2ts")), data).unwrap();
    }

    let disc = Disc::open(&root).unwrap();
    let main = disc.main_title().unwrap();
    assert_eq!(main.name, "00800.mpls");
    assert_eq!(main.playlist.items.len(), 2);

    let a = disc
        .analyze(main, ScanMode::Full, &Progress::default())
        .unwrap();
    assert_eq!(a.sizes.get(0x1011), 4 * 500 * 192);
    assert_eq!(a.sizes.get(0x1100), 500 * 192);
    assert_eq!(a.sizes.get(0x1200), 500 * 192);
    assert_eq!(a.sizes.total(), main.size_bytes);
    std::fs::remove_dir_all(root).unwrap();
}
