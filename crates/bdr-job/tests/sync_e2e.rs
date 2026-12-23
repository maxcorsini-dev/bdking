//! Prova del sincrono audio/video nella ricodifica di un titolo fatto di più
//! pezzi tagliati a metà tra due fotogrammi chiave, con FFmpeg e tsMuxeR veri.
//!
//! La sorgente "scrive" il secondo in corso sia nel video (luminosità) sia
//! nell'audio (frequenza del tono): nel disco finale, a ogni istante, le due
//! cifre devono coincidere. Uno sfasamento di oltre 150 ms fa fallire la prova.
//!
//! `cargo test -p bdr-job --test sync_e2e -- --ignored` (serve tsMuxeR).

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use bdr_formats::disc::Disc;
use bdr_job::runner::Outcome;
use bdr_job::{
    AudioCodec, AudioTrack, Encoder, JobSpec, Output, Reencode, Segment, VideoCodec, VideoTrack,
};

const TICKS: f64 = 45_000.0;

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bdking-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(prog: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(prog)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{prog} non trovato: {e}"));
    assert!(
        out.status.success(),
        "{prog}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let mut a = vec!["-hide_banner", "-loglevel", "error", "-y"];
    a.extend(args);
    run("ffmpeg", &a)
}

/// Cifra (0-9) scritta nel video all'istante `t` del file.
fn video_digit(file: &Path, t: f64) -> u32 {
    let ts = format!("{t:.3}");
    // -ss dopo -i: FFmpeg decodifica dall'inizio, preciso al fotogramma.
    let raw = ffmpeg(&[
        "-i",
        file.to_str().unwrap(),
        "-ss",
        &ts,
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-",
    ]);
    // Solo il piano della luminosità (Y), senza conversioni di gamma.
    let y = &raw[..1280 * 720];
    let mean = y.iter().map(|&b| b as f64).sum::<f64>() / y.len() as f64;
    (mean / 25.0).round() as u32
}

/// Cifra (0-9) scritta nell'audio all'istante `t`: frequenza del tono.
fn audio_digit(file: &Path, t: f64, track: usize) -> u32 {
    let ts = format!("{t:.3}");
    let map = format!("0:a:{track}");
    let raw = ffmpeg(&[
        "-i",
        file.to_str().unwrap(),
        "-ss",
        &ts,
        "-map",
        &map,
        "-t",
        "0.1",
        "-ac",
        "1",
        "-ar",
        "48000",
        "-f",
        "s16le",
        "-",
    ]);
    let samples: Vec<i16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] < 0) != (w[1] < 0))
        .count() as f64;
    let freq = crossings / 2.0 / (samples.len() as f64 / 48_000.0);
    ((freq - 400.0) / 100.0).round() as u32
}

#[test]
#[ignore]
fn direct_copy_of_cut_pieces_stays_in_sync() {
    case("copia", false);
}

#[test]
#[ignore]
fn reencode_of_cut_pieces_stays_in_sync() {
    case("ricodifica", true);
}

fn case(name: &str, reencode: bool) {
    let dir = temp(name);

    // 1. Sorgente di 60 s: luminosità e tono cambiano ogni secondo.
    let ts = dir.join("film.ts");
    ffmpeg(&[
        "-f", "lavfi", "-i",
        "color=c=black:s=1280x720:r=24000/1001:d=60,format=yuv420p,geq=lum='25*mod(floor(T),10)':cb=128:cr=128",
        "-f", "lavfi", "-i",
        "aevalsrc='0.5*sin(2*PI*(400+100*mod(floor(t),10))*t)':s=48000:d=60",
        "-map", "0:v", "-map", "1:a", "-map", "1:a",
        "-c:v", "libx264", "-preset", "ultrafast", "-b:v", "6M",
        "-x264-params", "bluray-compat=1:keyint=24:min-keyint=24:scenecut=0:nal-hrd=vbr:vbv-maxrate=9000:vbv-bufsize=9000",
        "-c:a", "ac3", "-b:a", "448k", "-f", "mpegts", ts.to_str().unwrap(),
    ]);

    // 2. tsMuxeR ne fa un disco vero (CLPI e playlist scritti da lui).
    let src = dir.join("SORGENTE");
    let meta = dir.join("sorgente.meta");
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
    let tsmuxer = bdr_tools::find(bdr_tools::Tool::TsMuxer).expect("tsMuxeR non trovato");
    let tsm = tsmuxer.to_str().unwrap();
    run(tsm, &[meta.to_str().unwrap(), src.to_str().unwrap()]);

    // 3. Playlist con due pezzi che iniziano su un fotogramma chiave (ogni
    //    24 fotogrammi, cioè ogni 1.001 s) e finiscono dove capita:
    //    10.010-30.030 s e 40.040-55.055 s della sorgente. Come nei dischi veri,
    //    dove ogni pezzo parte da un punto d'ingresso.
    let disc = Disc::open(&src).unwrap();
    let first = &disc.titles[0].playlist.items[0];
    let clip = first.clip.clone();
    let base = first.in_time;
    let at = |s: f64| base + (s * TICKS).round() as u32;
    let streams: Vec<support::Stream> = vec![
        (support::VIDEO, 0x1b, ""),
        (0x1100, 0x81, "eng"),
        (0x1101, 0x81, "ita"),
    ];
    let pl = support::mpls(
        &[
            (&clip, at(10.010), at(30.030)),
            (&clip, at(40.040), at(55.055)),
        ],
        &streams,
    );
    support::write_playlist(&src, "00800", &pl);
    let disc = Disc::open(&src).unwrap();
    let title = disc
        .titles
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case("00800.mpls"))
        .expect("playlist 00800");
    assert!((title.playlist.duration_secs() - 35.035).abs() < 0.01);

    // 4. Ricodifica con x264, la prima traccia audio convertita e la seconda copiata.
    let out = dir.join("RISULTATO");
    let spec = JobSpec {
        mkv: None,
        segments: disc
            .segments(title)
            .into_iter()
            .map(|g| Segment {
                path: g.path,
                in_secs: g.in_secs,
                out_secs: g.out_secs,
                clip_start_secs: g.clip_start_secs,
                clip_end_secs: g.clip_end_secs,
            })
            .collect(),
        playlist: Some(disc.playlist_path(title)),
        duration_secs: title.playlist.duration_secs(),
        chapters_secs: Vec::new(),
        video: VideoTrack {
            pid: support::VIDEO,
            codec: VideoCodec::Avc,
            fps: Some("23.976".into()),
            uhd: false,
        },
        extra_video_pids: Vec::new(),
        audio: vec![
            AudioTrack {
                pid: 0x1100,
                codec: AudioCodec::Ac3,
                language: Some("eng".into()),
                convert_to_ac3_kbps: reencode.then_some(384),
                channels: None,
            },
            AudioTrack {
                pid: 0x1101,
                codec: AudioCodec::Ac3,
                language: Some("ita".into()),
                convert_to_ac3_kbps: None,
                channels: None,
            },
        ],
        subtitles: Vec::new(),
        start_subtitle: None,
        reencode: reencode.then(|| Reencode {
            frame: None,
            encoder: Encoder::X264,
            video_kbps: 4000,
            two_pass: false,
            preset: "ultrafast".into(),
            hdr: None,
            resize_720: false,
            deinterlace: false,
            quality: 0,
        }),
        output: Output::BdmvFolder,
        out_path: out.clone(),
        work_dir: dir.join("lavoro"),
    };
    let steps = bdr_job::build_steps(&spec).unwrap();
    let job = bdr_job::runner::spawn(steps);
    while job.snapshot().outcome == Outcome::Running {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let log = job.log_all().join("\n");
    assert_eq!(job.snapshot().outcome, Outcome::Done, "{log}");

    // 5. Il film risultante: stessi fps, stessa durata, video e audio allineati.
    let m2ts = std::fs::read_dir(out.join("BDMV").join("STREAM"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .max_by_key(|p| std::fs::metadata(p).unwrap().len())
        .unwrap();
    let probe = String::from_utf8(run(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=r_frame_rate,nb_read_packets",
            "-of",
            "csv=p=0",
            m2ts.to_str().unwrap(),
        ],
    ))
    .unwrap();
    let mut f = probe.trim().split(',');
    assert_eq!(f.next(), Some("24000/1001"), "fps cambiati: {probe}");
    let frames: f64 = f.next().unwrap().parse().unwrap();
    let expected = 35.035 * 24000.0 / 1001.0;
    assert!(
        (frames - expected).abs() <= 2.0,
        "fotogrammi {frames}, attesi {expected:.0}\n{log}"
    );

    // Istanti del risultato dove la sorgente è a .15 e .85 di un secondo.
    // Primo pezzo: sorgente = 10.010 + t. Secondo: sorgente = 40.040 + (t - 20.020).
    for (t, src_t) in [
        (2.14, 12.15),
        (2.84, 12.85),
        (14.14, 24.15),
        (21.13, 41.15),
        (21.83, 41.85),
        (30.13, 50.15),
        (30.83, 50.85),
    ] {
        let want = (src_t as u32) % 10;
        assert_eq!(video_digit(&m2ts, t), want, "video a {t} s\n{log}");
        assert_eq!(audio_digit(&m2ts, t, 0), want, "audio convertito a {t} s");
        assert_eq!(audio_digit(&m2ts, t, 1), want, "audio copiato a {t} s");
    }
    if std::env::var_os("BDKING_KEEP_TEST").is_none() {
        let _ = std::fs::remove_dir_all(dir);
    }
}
