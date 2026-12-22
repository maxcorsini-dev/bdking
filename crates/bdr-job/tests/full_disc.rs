//! Copia del disco completo su un disco di prova.
//!
//! La prova con FFmpeg rilegge l'ISO con libbluray, cioè come farebbe un lettore:
//!     cargo test -p bdr-job --test full_disc -- --ignored

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use bdr_formats::edit::{DiscEditor, Removed};
use bdr_formats::mpls::Playlist;
use bdr_job::full_disc::{spawn, FullDiscSpec};
use bdr_job::runner::Outcome;
use bdr_job::Output;
use support::*;

const STREAMS: [Stream; 5] = [
    (VIDEO, 0x1b, ""),
    (0x1100, 0x81, "eng"),
    (0x1101, 0x81, "fra"),
    (0x1102, 0x81, "ita"),
    (0x1200, 0x90, "fra"),
];

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bdking-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Flusso finto: un fotogramma con PES e PTS ogni 10 pacchetti.
fn fake_m2ts(frames: usize, pids: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut push = |pid: u16, head: &[u8]| {
        let mut p = vec![0, 0, 0, 0, 0x47, 0x40 | (pid >> 8) as u8, pid as u8];
        p.extend(head);
        p.resize(192, 0xff);
        out.extend(p);
    };
    for f in 0..frames {
        let t = 900_000 + f as u64 * 3754;
        let pes = [
            0,
            0,
            1,
            0xe0,
            0,
            0,
            0x80,
            0x80,
            5,
            0x21 | ((t >> 30) as u8) << 1,
            (t >> 22) as u8,
            ((t >> 15) as u8) << 1 | 1,
            (t >> 7) as u8,
            (t as u8) << 1 | 1,
        ];
        for pid in pids {
            push(*pid, &[0x10]);
        }
        let mut head = vec![0x30, 1, if f % 24 == 0 { 0x40 } else { 0 }];
        head.extend(pes);
        push(VIDEO, &head);
        for _ in 0..4 {
            push(VIDEO, &[0x10]);
        }
    }
    while out.len() % 6144 != 0 {
        let mut p = vec![0, 0, 0, 0, 0x47, 0x1f, 0xff, 0x10];
        p.resize(192, 0xff);
        out.extend(p);
    }
    out
}

fn run(spec: FullDiscSpec) -> (Outcome, String) {
    let job = spawn(spec);
    loop {
        let s = job.snapshot();
        if s.outcome != Outcome::Running {
            return (s.outcome, job.log_all().join("\n"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn removed(clips: &[&str], pids: &[u16]) -> Removed {
    clips
        .iter()
        .map(|c| (c.to_string(), pids.iter().copied().collect()))
        .collect()
}

fn check_index(root: &Path, clip: &str, source: &[u8]) {
    let m2ts = std::fs::read(root.join(format!("BDMV/STREAM/{clip}.m2ts"))).unwrap();
    let clpi = std::fs::read(root.join(format!("BDMV/CLIPINF/{clip}.clpi"))).unwrap();
    assert_eq!(m2ts.len() % 6144, 0);
    let packets = u32::from_be_bytes(clpi[56..60].try_into().unwrap());
    assert_eq!(packets as usize, m2ts.len() / 192);
    let index = read_index(&clpi);
    let expected = access_points(source);
    assert_eq!(index.len(), expected.len());
    for ((spn, t), (_, original)) in index.iter().zip(&expected) {
        let p = &m2ts[*spn as usize * 192..][..192];
        assert_eq!(
            (pid(p), pts(p)),
            (VIDEO, Some(*original)),
            "pacchetto {spn}"
        );
        assert_eq!(*t, original >> 9 << 9);
    }
}

#[test]
fn removes_tracks_and_keeps_numbering() {
    let dir = temp("completo");
    let src = dir.join("FILM");
    // Oltre 131072 pacchetti: l'indice cambia numero di gruppi.
    let film = fake_m2ts(16_000, &[0x1100, 0x1101, 0x1102, 0x1200]);
    let logo = fake_m2ts(100, &[0x1101]);
    let (a, b) = write_clip(&src, "00001", &film, &STREAMS);
    let (c, d) = write_clip(&src, "00002", &logo, &[STREAMS[0], STREAMS[2]]);
    write_playlist(
        &src,
        "00800",
        &mpls(&[("00002", c, d), ("00001", a, b)], &STREAMS),
    );
    write_playlist(&src, "00001", &mpls(&[("00002", c, d)], &STREAMS[..3]));
    write(&src, "BDMV/index.bdmv", b"INDX0200");
    write(&src, "BDMV/JAR/00000.jar", b"menu");
    write(&src, "AACS/altro.bin", b"x");
    std::fs::create_dir_all(src.join("BDMV/AUXDATA")).unwrap();
    std::fs::create_dir_all(src.join("CERTIFICATE")).unwrap();

    let editor = DiscEditor::load(&src.join("BDMV")).unwrap();
    assert_eq!(
        editor.editable_clips("00800.mpls", 0x1101),
        ["00001", "00002"]
    );
    assert_eq!(editor.shared_with("00001.mpls"), 1);

    let out = dir.join("COPIA");
    let spec = FullDiscSpec {
        bdmv: src.join("BDMV"),
        removed: removed(&["00001", "00002"], &[0x1100, 0x1101, 0x1200]),
        output: Output::BdmvFolder,
        out_path: out.clone(),
        label: "FILM".into(),
    };
    let (outcome, log) = run(spec.clone());
    assert_eq!(outcome, Outcome::Done, "{log}");
    assert!(!log.contains("Attenzione"), "{log}");
    check_index(&out, "00001", &film);

    let new = std::fs::read(out.join("BDMV/STREAM/00001.m2ts")).unwrap();
    assert!(new
        .chunks(192)
        .all(|p| [VIDEO, 0x1102, 0x1fff].contains(&pid(p))));
    // Il logo ha solo l'audio francese: resta com'era.
    assert_eq!(
        std::fs::read(out.join("BDMV/STREAM/00002.m2ts")).unwrap(),
        logo
    );

    // Stesso numero di tracce nella playlist, con quelle tolte che puntano all'italiano.
    let p = Playlist::from_file(out.join("BDMV/PLAYLIST/00800.mpls")).unwrap();
    let audio = |i: usize| -> Vec<(u16, String)> {
        p.items[i]
            .streams
            .audio
            .iter()
            .map(|s| (s.pid.unwrap(), s.language.clone().unwrap()))
            .collect()
    };
    assert_eq!(audio(1), vec![(0x1102, "ita".to_string()); 3]);
    assert_eq!(audio(0)[1], (0x1101, "fra".to_string()));
    assert_eq!(p.items[1].streams.subtitles[0].pid, Some(0x1200));

    for f in ["PLAYLIST/00800.mpls", "CLIPINF/00001.clpi"] {
        assert_eq!(
            std::fs::read(out.join("BDMV").join(f)).unwrap(),
            std::fs::read(out.join("BDMV/BACKUP").join(f)).unwrap()
        );
    }
    assert!(out.join("BDMV/AUXDATA").is_dir() && out.join("CERTIFICATE").is_dir());
    assert!(!out.join("AACS").exists());

    // Non sovrascrive un disco già presente.
    let (outcome, _) = run(spec);
    assert!(matches!(outcome, Outcome::Failed(_)));
    assert!(out.join("BDMV/index.bdmv").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn refuses_protected_discs() {
    let dir = temp("protetto");
    let src = dir.join("FILM");
    let mut m2ts = fake_m2ts(50, &[0x1100]);
    let (a, b) = write_clip(&src, "00001", &m2ts, &STREAMS[..2]);
    write_playlist(&src, "00001", &mpls(&[("00001", a, b)], &STREAMS[..2]));
    for unit in m2ts.chunks_mut(6144) {
        unit[16..].iter_mut().for_each(|b| *b ^= 0x5a);
    }
    write(&src, "BDMV/STREAM/00001.m2ts", &m2ts);
    let iso = dir.join("film.iso");
    std::fs::write(&iso, "immagine precedente").unwrap();
    let (outcome, _) = run(FullDiscSpec {
        bdmv: src.join("BDMV"),
        removed: Removed::new(),
        output: Output::Iso,
        out_path: iso.clone(),
        label: "FILM".into(),
    });
    assert!(matches!(outcome, Outcome::Failed(e) if e.contains("protetto")));
    assert_eq!(std::fs::read(&iso).unwrap(), b"immagine precedente");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

fn ffmpeg(args: &[&str]) -> String {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg non trovato");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Impronta di una traccia letta con libbluray dalla playlist 800.
fn track_md5(disc: &Path, map: &str) -> String {
    let url = format!("bluray:{}", disc.display());
    // FFmpeg ignora le playlist sotto i 3 minuti.
    ffmpeg(&[
        "-playlist",
        "800",
        "-i",
        &url,
        "-map",
        map,
        "-c",
        "copy",
        "-f",
        "md5",
        "-",
    ])
}

#[test]
#[ignore]
fn iso_plays_with_libbluray() {
    let dir = temp("iso");
    let src = dir.join("FILM");
    let clip = dir.join("clip.m2ts");
    // FFmpeg ignora le playlist sotto i 3 minuti.
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24000/1001:duration=185",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=185",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:duration=185",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:duration=185",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-map",
        "3:a",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "1500k",
        "-minrate",
        "1500k",
        "-maxrate",
        "1500k",
        "-bufsize",
        "1500k",
        "-x264-params",
        "nal-hrd=cbr:keyint=24:min-keyint=24:scenecut=0:bframes=2",
        "-c:a",
        "ac3",
        "-b:a",
        "640k",
        "-streamid",
        "0:0x1011",
        "-streamid",
        "1:0x1100",
        "-streamid",
        "2:0x1101",
        "-streamid",
        "3:0x1102",
        "-f",
        "mpegts",
        "-mpegts_m2ts_mode",
        "1",
        clip.to_str().unwrap(),
    ]);
    let mut film = std::fs::read(&clip).unwrap();
    film.truncate(film.len() / 6144 * 6144);
    assert!(
        film.len() / 192 > 0x20000,
        "clip troppo piccolo per la prova"
    );
    let (a, b) = write_clip(&src, "00001", &film, &STREAMS[..4]);
    write_playlist(&src, "00800", &mpls(&[("00001", a, b)], &STREAMS[..4]));

    let iso = dir.join("film.iso");
    let (outcome, log) = run(FullDiscSpec {
        bdmv: src.join("BDMV"),
        removed: removed(&["00001"], &[0x1100, 0x1101]),
        output: Output::Iso,
        out_path: iso.clone(),
        label: "FILM DI PROVA".into(),
    });
    assert_eq!(outcome, Outcome::Done, "{log}");

    assert_eq!(track_md5(&src, "0:v:0"), track_md5(&iso, "0:v:0"));
    // L'italiano era la terza traccia, ora è l'unica nel flusso.
    assert_eq!(track_md5(&src, "0:a:2"), track_md5(&iso, "0:a:0"));
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=id,codec_type"])
        .args(["-of", "csv=p=0", "-playlist", "800"])
        .arg(format!("bluray:{}", iso.display()))
        .output()
        .unwrap();
    let probe = String::from_utf8_lossy(&probe.stdout);
    assert!(probe.contains("0x1102"), "{probe}");
    assert!(
        !probe.contains("0x1100") && !probe.contains("0x1101"),
        "{probe}"
    );

    let out = dir.join("CARTELLA");
    let (outcome, log) = run(FullDiscSpec {
        bdmv: src.join("BDMV"),
        removed: removed(&["00001"], &[0x1100, 0x1101]),
        output: Output::BdmvFolder,
        out_path: out.clone(),
        label: String::new(),
    });
    assert_eq!(outcome, Outcome::Done, "{log}");
    check_index(&out, "00001", &film);
    if std::env::var_os("BDKING_KEEP_TEST").is_none() {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Indice, CLPI e PMT scritti da tsMuxeR, non da questo progetto.
#[test]
#[ignore]
fn disc_made_by_tsmuxer() {
    let dir = temp("tsmuxer");
    let ts = dir.join("film.ts");
    ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=24000/1001:duration=60",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=60",
        "-f", "lavfi", "-i", "sine=frequency=880:duration=60",
        "-map", "0:v", "-map", "1:a", "-map", "2:a",
        "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-b:v", "6M",
        "-x264-params", "bluray-compat=1:keyint=24:min-keyint=24:scenecut=0:nal-hrd=vbr:vbv-maxrate=9000:vbv-bufsize=9000",
        "-c:a", "ac3", "-b:a", "640k", "-f", "mpegts",
        ts.to_str().unwrap(),
    ]);
    let meta = dir.join("disco.meta");
    let t = ts.display();
    std::fs::write(
        &meta,
        format!(
            "MUXOPT --no-pcr-on-video-pid --new-audio-pes --blu-ray --vbr\n\
             V_MPEG4/ISO/AVC, \"{t}\", track=256\n\
             A_AC3, \"{t}\", track=257, lang=eng\n\
             A_AC3, \"{t}\", track=258, lang=ita\n"
        ),
    )
    .unwrap();
    let src = dir.join("FILM");
    let tool = bdr_tools::find(bdr_tools::Tool::TsMuxer).expect("tsMuxeR non trovato");
    let out = Command::new(tool).arg(&meta).arg(&src).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let editor = DiscEditor::load(&src.join("BDMV")).unwrap();
    assert!(editor.unreadable.is_empty(), "{:?}", editor.unreadable);
    let (clip, info) = editor.clips.iter().next().unwrap();
    let audio: Vec<u16> = info
        .streams
        .iter()
        .filter(|s| s.codec().is_audio())
        .map(|s| s.pid)
        .collect();
    assert_eq!(audio.len(), 2);

    let copy = dir.join("COPIA");
    let (outcome, log) = run(FullDiscSpec {
        bdmv: src.join("BDMV"),
        removed: removed(&[clip], &audio[..1]),
        output: Output::BdmvFolder,
        out_path: copy.clone(),
        label: String::new(),
    });
    assert_eq!(outcome, Outcome::Done, "{log}");
    assert!(!log.contains("Attenzione"), "{log}");

    // Ogni voce dell'indice porta allo stesso pacchetto di prima.
    let read = |root: &Path, dir: &str, ext: &str| {
        std::fs::read(root.join(format!("BDMV/{dir}/{clip}.{ext}"))).unwrap()
    };
    let old = read(&src, "STREAM", "m2ts");
    let new = read(&copy, "STREAM", "m2ts");
    let old_index = read_index(&read(&src, "CLIPINF", "clpi"));
    let new_index = read_index(&read(&copy, "CLIPINF", "clpi"));
    assert!(old_index.len() > 50 && old_index.len() == new_index.len());
    for ((a, t), (b, u)) in old_index.iter().zip(&new_index) {
        assert_eq!(t, u);
        assert_eq!(
            old[*a as usize * 192..][..192],
            new[*b as usize * 192..][..192]
        );
    }
    let kept = |data: &[u8], pid_: u16| data.chunks(192).filter(|p| pid(p) == pid_).count();
    assert_eq!(kept(&new, audio[0]), 0);
    assert_eq!(kept(&new, audio[1]), kept(&old, audio[1]));
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(copy.join(format!("BDMV/STREAM/{clip}.m2ts")))
        .output()
        .unwrap();
    let probe = String::from_utf8_lossy(&probe.stdout);
    assert_eq!(
        probe.lines().filter(|l| l.starts_with("audio")).count(),
        1,
        "{probe}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
