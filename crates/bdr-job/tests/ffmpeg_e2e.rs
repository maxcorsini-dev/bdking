//! Prova completa con FFmpeg vero su un piccolo file M2TS generato al volo.
//! Richiede `ffmpeg` e `ffprobe` nel PATH (o in BDKING_TOOLS_DIR):
//!     cargo test -p bdr-job --test ffmpeg_e2e -- --ignored

use std::path::{Path, PathBuf};
use std::process::Command;

use bdr_job::runner::{spawn, Outcome};
use bdr_job::*;

fn make_sample(dir: &Path) -> PathBuf {
    let out = dir.join("00001.m2ts");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24000/1001:duration=4",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"])
        .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=4"])
        .args(["-map", "0:v", "-map", "1:a", "-map", "2:a"])
        .args([
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error:keyint=24:min-keyint=24:scenecut=0",
        ])
        .args(["-c:a", "ac3", "-b:a", "192k"])
        .args([
            "-streamid",
            "0:0x1011",
            "-streamid",
            "1:0x1100",
            "-streamid",
            "2:0x1101",
        ])
        .args([
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=ita",
        ])
        .args(["-f", "mpegts", "-mpegts_m2ts_mode", "1"])
        .arg(&out)
        .status()
        .expect("ffmpeg non trovato");
    assert!(status.success());
    out
}

fn wait(steps: Vec<Step>) {
    let job = spawn(steps);
    loop {
        let s = job.snapshot();
        match s.outcome {
            Outcome::Running => std::thread::sleep(std::time::Duration::from_millis(100)),
            Outcome::Done => break,
            other => panic!("{other:?}\n{}", job.log_tail(40).join("\n")),
        }
    }
}

#[test]
#[ignore]
fn reencode_convert_and_mkv_with_real_ffmpeg() {
    let dir = std::env::temp_dir().join(format!("bdking-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = make_sample(&dir);

    let start = start_time(&src);
    // Le misure per PID devono trovare video e due audio.
    let sizes = bdr_formats_check(&src);
    assert!(
        sizes.0 > 0 && sizes.1 > 0,
        "PID attesi non trovati: {sizes:?}"
    );

    // 1) Ricodifica x265 a due passate + conversione audio (il mux tsMuxeR lo saltiamo).
    let spec = JobSpec {
        mkv: None,
        // Primo pezzo: solo i primi 2 secondi del file; secondo pezzo: tutto il file.
        segments: vec![
            Segment {
                path: src.clone(),
                in_secs: start,
                out_secs: start + 2.0,
                clip_start_secs: None,
                clip_end_secs: None,
            },
            Segment {
                path: src.clone(),
                in_secs: start,
                out_secs: start + 4.0,
                clip_start_secs: None,
                clip_end_secs: None,
            },
        ],
        playlist: None,
        duration_secs: 6.0,
        chapters_secs: vec![0.0],
        video: VideoTrack {
            pid: 0x1011,
            codec: VideoCodec::Hevc,
            fps: Some("23.976".into()),
            uhd: false,
        },
        extra_video_pids: vec![],
        audio: vec![AudioTrack {
            pid: 0x1101,
            codec: AudioCodec::Ac3,
            language: Some("ita".into()),
            convert_to_ac3_kbps: Some(128),
            channels: None,
        }],
        subtitles: vec![],
        start_subtitle: None,
        reencode: Some(Reencode {
            encoder: Encoder::X265,
            video_kbps: 300,
            two_pass: true,
            preset: "ultrafast".into(),
            hdr: None,
            resize_720: false,
            deinterlace: false,
            quality: 3,
            frame: None,
        }),
        output: Output::BdmvFolder,
        out_path: dir.join("out"),
        work_dir: dir.join("work"),
    };
    std::fs::create_dir_all(&spec.work_dir).unwrap();
    let steps: Vec<Step> = build_steps(&spec)
        .unwrap()
        .into_iter()
        .filter(|s| s.tool == bdr_tools::Tool::Ffmpeg)
        .collect();
    assert_eq!(steps.len(), 3);
    wait(steps);
    assert!(
        std::fs::metadata(video_es_path(&spec)).unwrap().len() > 1000,
        "video ricodificato vuoto"
    );
    assert!(
        std::fs::metadata(audio_es_path(&spec, 0x1101))
            .unwrap()
            .len()
            > 1000
    );

    // 2) Copia diretta in MKV tenendo solo l'audio italiano.
    let mut mkv = spec.clone();
    mkv.reencode = None;
    mkv.output = Output::Mkv;
    mkv.out_path = dir.join("film.mkv");
    wait(build_steps(&mkv).unwrap());
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type:stream_tags=language",
            "-of",
            "csv=p=0",
        ])
        .arg(&mkv.out_path)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&probe.stdout);
    assert_eq!(
        out.lines().filter(|l| l.starts_with("audio")).count(),
        1,
        "{out}"
    );
    assert!(out.contains("ita"), "{out}");
    let d = duration(&mkv.out_path);
    assert!(
        (d - 6.0).abs() < 0.4,
        "durata {d}: i tagli dei pezzi non sono stati rispettati"
    );

    std::fs::remove_dir_all(dir).unwrap();
}

/// Conta i pacchetti per PID leggendo il file direttamente (stesso formato di bdr-formats).
fn bdr_formats_check(path: &Path) -> (u64, u64) {
    let data = std::fs::read(path).unwrap();
    let (mut video, mut audio) = (0u64, 0u64);
    for p in data.as_chunks::<192>().0 {
        assert_eq!(p[4], 0x47, "pacchetto M2TS non allineato");
        let pid = (u16::from(p[5] & 0x1f) << 8) | u16::from(p[6]);
        match pid {
            0x1011 => video += 192,
            0x1100 | 0x1101 => audio += 192,
            _ => {}
        }
    }
    (video, audio)
}

#[test]
#[ignore]
fn reads_hdr10_metadata_with_real_ffprobe() {
    let dir = std::env::temp_dir().join(format!("bdking-e2e-hdr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("hdr.m2ts");
    let md = "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)";
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24:duration=1"])
        .args(["-c:v", "libx265", "-pix_fmt", "yuv420p10le"])
        .arg("-x265-params")
        .arg(format!(
            "log-level=error:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display={md}:max-cll=1000,400"
        ))
        .args(["-streamid", "0:0x1011", "-f", "mpegts", "-mpegts_m2ts_mode", "1"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    let probe = Command::new("ffprobe")
        .args(hdr::ffprobe_args(&out.to_string_lossy(), 0x1011))
        .output()
        .unwrap();
    let meta = hdr::parse_ffprobe(&String::from_utf8_lossy(&probe.stdout))
        .expect("metadati HDR non letti");
    assert_eq!(meta.master_display.as_deref(), Some(md));
    assert_eq!(meta.max_cll.as_deref(), Some("1000,400"));
    std::fs::remove_dir_all(dir).unwrap();
}

fn ffprobe_value(path: &Path, entry: &str) -> f64 {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            entry,
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("0")
        .trim()
        .parse()
        .unwrap_or(0.0)
}

fn start_time(path: &Path) -> f64 {
    ffprobe_value(path, "format=start_time")
}

fn duration(path: &Path) -> f64 {
    ffprobe_value(path, "format=duration")
}
