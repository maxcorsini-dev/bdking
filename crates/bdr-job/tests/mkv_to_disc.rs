//! Da MKV a disco Blu-ray con gli strumenti veri: FFmpeg, ffprobe e tsMuxeR.
//!     cargo test -p bdr-job --test mkv_to_disc -- --ignored

use std::path::{Path, PathBuf};
use std::process::Command;

use bdr_formats::disc::Disc;
use bdr_formats::mkv::MkvTrackType;
use bdr_formats::Codec;
use bdr_job::mkv::{disc_bytes, MkvChoices, MkvInfo, Severity, SubtitleKind};
use bdr_job::runner::{spawn, Outcome};
use bdr_job::{build_steps, Output};

const SRT: &str = "1\n00:00:01,000 --> 00:00:03,000\nPerché è così\n\n\
                   2\n00:00:05,000 --> 00:00:08,000\n<i>Seconda riga</i>\n";

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bdking-mkv-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.srt"), SRT).unwrap();
    d
}

fn tool(name: &str, dir: &Path, args: &str) -> String {
    let out = Command::new(name)
        .current_dir(dir)
        .args(args.split_whitespace())
        .output()
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(
        out.status.success(),
        "{args}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn ffmpeg(dir: &Path, args: &str) -> String {
    tool(
        "ffmpeg",
        dir,
        &format!("-hide_banner -loglevel error -y {args}"),
    )
}

/// Tutte le tracce che si possono tenere, convertendo solo dove serve.
fn choices(info: &MkvInfo, dir: &Path, output: Output) -> MkvChoices {
    MkvChoices {
        audio: info.audio.iter().map(|a| (a.number, None)).collect(),
        subtitles: info.subtitles.iter().map(|s| s.number).collect(),
        start_subtitle: None,
        fits: true,
        available_kbps: 30_000,
        force_reencode: false,
        gpu: None,
        two_pass: false,
        quality: 0,
        resize_720: false,
        output,
        out_path: dir.join(if output == Output::Iso {
            "FILM.iso"
        } else {
            "FILM"
        }),
        work_dir: dir.join("lavoro"),
    }
}

fn run(info: &MkvInfo, c: &MkvChoices) -> String {
    std::fs::create_dir_all(&c.work_dir).unwrap();
    let spec = info.job(c, info.file_bytes).unwrap();
    let job = spawn(build_steps(&spec).unwrap());
    loop {
        match job.snapshot().outcome {
            Outcome::Running => std::thread::sleep(std::time::Duration::from_millis(100)),
            Outcome::Done => break,
            other => panic!("{other:?}\n{}", job.log_all().join("\n")),
        }
    }
    let log = job.log_all().join("\n");
    println!("{log}");
    log
}

/// Disco in una cartella: codec della playlist e percorso dell'unico clip.
fn read_disc(root: &Path) -> (Disc, Vec<Codec>, PathBuf) {
    let disc = Disc::open(root).unwrap();
    assert_eq!(disc.titles.len(), 1);
    let t = &disc.titles[0];
    let st = t.playlist.streams().unwrap();
    let codecs = st
        .video
        .iter()
        .chain(&st.audio)
        .chain(&st.subtitles)
        .map(|s| s.codec)
        .collect();
    let clip = disc.segments(t)[0].path.clone();
    (disc, codecs, clip)
}

/// Copia diretta in ISO, riletta con libbluray come farebbe un lettore.
#[test]
#[ignore]
fn compatible_mkv_becomes_a_playable_iso() {
    let dir = temp("iso");
    // FFmpeg ignora le playlist sotto i 3 minuti.
    ffmpeg(
        &dir,
        "-f lavfi -i testsrc2=size=1920x1080:rate=24000/1001:duration=185 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=185 \
         -f lavfi -i sine=frequency=880:sample_rate=44100:duration=185 -i a.srt \
         -map 0:v -map 1:a -map 2:a -map 3:s -map 3:s \
         -c:v libx264 -preset ultrafast -pix_fmt yuv420p -b:v 3M \
         -x264-params bluray-compat=1:keyint=24:slices=4:level=4.1 \
         -c:a:0 ac3 -ac:a:0 6 -b:a:0 640k -c:a:1 aac -ac:a:1 2 -c:s copy \
         -metadata:s:a:0 language=eng -metadata:s:a:1 language=ita \
         -metadata:s:s:0 language=eng -metadata:s:s:1 language=ita film.mkv",
    );
    let mkv = dir.join("film.mkv");
    let info = MkvInfo::open(&mkv).unwrap();
    println!("{info:#?}");
    assert!(info.video.issues().is_empty(), "{:?}", info.video.issues());
    assert!(!info.audio[0].must_convert() && info.audio[1].must_convert());

    // La traccia italiana, seconda nel file, diventa quella di partenza.
    let mut c = choices(&info, &dir, Output::BdmvFolder);
    c.audio.reverse();
    run(&info, &c);
    let (disc, _, _) = read_disc(&c.out_path);
    let audio = &disc.titles[0].playlist.streams().unwrap().audio;
    assert_eq!(audio[0].language.as_deref(), Some("ita"));
    let objects = std::fs::read(c.out_path.join("BDMV/MovieObject.bdmv")).unwrap();
    // Comando SetStream con valori immediati: audio 1, sottotitoli spenti.
    let command = [0x51, 0xc0, 0, 1, 0x80, 1, 0x80, 1];
    assert!(objects.windows(8).any(|w| w == command));

    // Sottotitoli italiani, secondi nel disco, visibili da subito.
    c.out_path = dir.join("SOTTOTITOLI");
    c.start_subtitle = Some(info.subtitles[1].number);
    run(&info, &c);
    let (disc, _, _) = read_disc(&c.out_path);
    let subtitles = &disc.titles[0].playlist.streams().unwrap().subtitles;
    assert_eq!(subtitles[1].language.as_deref(), Some("ita"));
    let objects = std::fs::read(c.out_path.join("BDMV/MovieObject.bdmv")).unwrap();
    let command = [0x51, 0xc0, 0, 1, 0x80, 1, 0xc0, 2];
    assert!(objects.windows(8).any(|w| w == command));

    let c = choices(&info, &dir, Output::Iso);
    let log = run(&info, &c);
    assert!(log.contains("Impostati audio e sottotitoli di avvio"));
    let iso = format!("bluray:{}", c.out_path.display());
    let probe = tool(
        "ffprobe",
        &dir,
        &format!(
            "-v error -show_entries stream=codec_name,channels,width,height:stream_tags=language:format=duration -of csv {iso}"
        ),
    );
    println!("{probe}");
    let count = |k: &str| probe.lines().filter(|l| l.contains(k)).count();
    assert_eq!(count("h264,1920,1080"), 1, "{probe}");
    assert_eq!(count("ac3"), 2, "{probe}");
    assert_eq!(count("hdmv_pgs_subtitle"), 2, "{probe}");
    let duration: f64 = probe
        .lines()
        .find_map(|l| l.strip_prefix("format,"))
        .and_then(|d| d.trim().parse().ok())
        .unwrap();
    assert!((duration - 185.0).abs() < 0.5, "durata {duration}");

    // Il video è lo stesso, fotogramma per fotogramma, e l'audio copiato pure.
    let md5 = |input: &str, args: &str| ffmpeg(&dir, &format!("-i {input} {args} -f md5 -"));
    assert_eq!(
        md5("film.mkv", "-map 0:v -fps_mode passthrough"),
        md5(&iso, "-map 0:v -fps_mode passthrough")
    );
    assert_eq!(
        md5("film.mkv", "-map 0:a:0 -c copy"),
        md5(&iso, "-map 0:a:0 -c copy")
    );

    let estimate = disc_bytes(MkvTrackType::Video, info.file_bytes);
    let real = std::fs::metadata(&c.out_path).unwrap().len();
    println!("MKV {}, stima {estimate}, ISO {real}", info.file_bytes);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Tutto da convertire: fotogramma tagliato, 10 bit, audio FLAC, sottotitoli ASS.
#[test]
#[ignore]
fn incompatible_mkv_is_converted() {
    let dir = temp("converti");
    ffmpeg(&dir, "-i a.srt a.ass");
    ffmpeg(
        &dir,
        "-f lavfi -i testsrc2=size=1920x800:rate=25:duration=12 \
         -f lavfi -i sine=frequency=440:duration=12 -i a.ass \
         -map 0:v -map 1:a -map 2:s -c:v libx264 -preset ultrafast -pix_fmt yuv420p10le \
         -c:a flac -c:s copy -metadata:s:a:0 language=ita film.mkv",
    );
    let info = MkvInfo::open(&dir.join("film.mkv")).unwrap();
    assert!(info.video.must_reencode());
    let c = choices(&info, &dir, Output::BdmvFolder);
    run(&info, &c);
    let (disc, codecs, clip) = read_disc(&c.out_path);
    assert_eq!(
        codecs,
        [Codec::Avc, Codec::Ac3, Codec::PresentationGraphics]
    );
    let d = disc.titles[0].playlist.duration_secs();
    assert!((d - 12.0).abs() < 0.3, "durata {d}");
    let probe = tool(
        "ffprobe",
        &dir,
        &format!(
            "-v error -select_streams v -show_entries stream=profile,width,height,pix_fmt,level,r_frame_rate,refs -of default {}",
            clip.display()
        ),
    );
    println!("{probe}");
    for want in ["width=1920", "height=1080", "pix_fmt=yuv420p\n", "level=41"] {
        assert!(probe.replace('\r', "").contains(want), "{want}: {probe}");
    }

    // Il risultato rimesso in un MKV ha sottotitoli PGS e si copia senza convertire nulla.
    ffmpeg(
        &dir,
        &format!("-i {} -map 0 -c copy giro.mkv", clip.display()),
    );
    // Come i file di MakeMKV: mkvmerge comprime i sottotitoli PGS.
    if let Some(mkvmerge) = bdr_tools::find(bdr_tools::Tool::Mkvmerge) {
        let ok = Command::new(mkvmerge)
            .current_dir(&dir)
            .args(["-q", "-o", "compresso.mkv", "giro.mkv"])
            .status()
            .unwrap();
        assert!(ok.success());
        std::fs::rename(dir.join("compresso.mkv"), dir.join("giro.mkv")).unwrap();
        println!("PGS compressi da mkvmerge");
    }
    let info = MkvInfo::open(&dir.join("giro.mkv")).unwrap();
    println!("{:?}", info.video.issues());
    assert!(!info.video.must_reencode());
    assert_eq!(info.subtitles[0].kind, SubtitleKind::Pgs);
    let mut c = choices(&info, &dir, Output::BdmvFolder);
    c.out_path = dir.join("GIRO");
    assert_eq!(build_steps(&info.job(&c, 1).unwrap()).unwrap().len(), 1);
    run(&info, &c);
    assert_eq!(
        read_disc(&c.out_path).1,
        [Codec::Avc, Codec::Ac3, Codec::PresentationGraphics]
    );
    // I sottotitoli arrivano interi: ogni riga è un'immagine e una cancellazione.
    let packets = |f: &Path| {
        let args = "-v error -select_streams s:0 -count_packets -show_entries stream=nb_read_packets -of csv=p=0";
        let n = tool("ffprobe", &dir, &format!("{args} {}", f.display()));
        n.lines().next().unwrap().trim_matches(',').to_string()
    };
    assert_eq!(packets(&clip), packets(&read_disc(&c.out_path).2));
    // La prima riga compare dopo un secondo, sia disegnata sia ricopiata.
    let start = |f: &Path, stream: &str| -> f64 {
        let args = format!(
            "-v error -select_streams {stream} -show_entries packet=pts_time -of csv=p=0 {}",
            f.display()
        );
        tool("ffprobe", &dir, &args)
            .lines()
            .filter_map(|l| l.trim_matches(',').parse().ok())
            .fold(f64::MAX, f64::min)
    };
    for f in [&clip, &read_disc(&c.out_path).2] {
        let t = start(f, "s:0") - start(f, "v:0");
        assert!(
            (0.5..1.1).contains(&t),
            "sottotitoli a {t} in {}",
            f.display()
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Audio che nel file comincia un secondo e mezzo dopo il video, copiato e convertito.
#[test]
#[ignore]
fn late_audio_stays_in_sync() {
    check_sync("ritardo", "0", "1.5", "anull", 1.5);
}

/// Video che comincia un secondo dopo l'audio, che ha due secondi di silenzio.
#[test]
#[ignore]
fn late_video_stays_in_sync() {
    check_sync("video", "1", "0", "adelay=2000:all=1", 1.0);
}

/// Unisce video e audio sullo stesso orologio e cerca dove finisce il silenzio.
fn silence_end(clip: &Path, track: usize) -> f64 {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-i"])
        .arg(clip)
        .args(["-map", "0:v", "-map", &format!("0:a:{track}")])
        .args([
            "-af",
            "aresample=async=1:first_pts=0,silencedetect=n=-40dB:d=0.3",
        ])
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    log.split("silence_end: ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("nessun silenzio iniziale\n{log}"))
}

/// `expected`: secondi tra il primo fotogramma e l'inizio del suono.
fn check_sync(name: &str, video_at: &str, audio_at: &str, filter: &str, expected: f64) {
    let dir = temp(name);
    ffmpeg(
        &dir,
        &format!(
            "-itsoffset {video_at} -f lavfi -i testsrc2=size=1280x720:rate=24000/1001:duration=8 \
         -itsoffset {audio_at} -f lavfi -i sine=frequency=440:sample_rate=48000:duration=6 \
         -map 0:v -map 1:a -map 1:a -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 \
         -af {filter} -c:a:0 ac3 -b:a:0 192k -c:a:1 aac film.mkv"
        ),
    );
    let info = MkvInfo::open(&dir.join("film.mkv")).unwrap();
    let c = choices(&info, &dir, Output::BdmvFolder);
    run(&info, &c);
    let (_, codecs, clip) = read_disc(&c.out_path);
    assert_eq!(codecs, [Codec::Avc, Codec::Ac3, Codec::Ac3]);
    for track in 0..2 {
        let end = silence_end(&clip, track);
        assert!((end - expected).abs() < 0.06, "traccia {track}: {end}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// 4K HDR10 copiato com'è in una struttura Blu-ray UHD.
#[test]
#[ignore]
fn uhd_hdr_mkv_is_copied() {
    let dir = temp("uhd");
    ffmpeg(
        &dir,
        "-f lavfi -i testsrc2=size=3840x2160:rate=24000/1001:duration=4 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=4 \
         -c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -x265-params \
         log-level=error:keyint=24:repeat-headers=1:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400 \
         -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc \
         -c:a ac3 -b:a 448k film.mkv",
    );
    let info = MkvInfo::open(&dir.join("film.mkv")).unwrap();
    let issues = info.video.issues();
    assert!(
        issues.iter().all(|i| i.severity == Severity::Advice),
        "{issues:?}"
    );
    let hdr = info.video.hdr.as_ref().unwrap();
    assert_eq!(hdr.max_cll.as_deref(), Some("1000,400"));
    let c = choices(&info, &dir, Output::BdmvFolder);
    run(&info, &c);
    let (disc, codecs, _) = read_disc(&c.out_path);
    assert_eq!(codecs, [Codec::Hevc, Codec::Ac3]);
    let st = disc.titles[0].playlist.streams().unwrap();
    assert!(st.video[0].is_uhd());
    println!("HDR: {:?}", st.video[0].dynamic_range_name());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Un TrueHD da solo blocca tsMuxeR: nel disco deve arrivare con la parte Dolby
/// Digital, intatto e in sincrono anche se comincia dopo il video.
#[test]
#[ignore]
fn truehd_gets_its_dolby_digital_part() {
    let dir = temp("truehd");
    ffmpeg(
        &dir,
        "-f lavfi -i testsrc2=size=1920x1080:rate=24:duration=20 \
         -itsoffset 1 -f lavfi -i sine=frequency=440:sample_rate=48000:duration=15 \
         -map 0:v -map 1:a -map 1:a -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 \
         -af adelay=1000:all=1 -c:a:0 truehd -ac:a:0 6 -c:a:1 ac3 -b:a:1 192k -strict -2 film.mkv",
    );
    let info = MkvInfo::open(&dir.join("film.mkv")).unwrap();
    assert!(!info.audio[0].must_convert() && !info.audio[0].better_converted());
    let c = choices(&info, &dir, Output::BdmvFolder);
    run(&info, &c);
    let (_, codecs, clip) = read_disc(&c.out_path);
    assert_eq!(codecs, [Codec::Avc, Codec::TrueHd, Codec::Ac3]);
    let probe = tool(
        "ffprobe",
        &dir,
        &format!(
            "-v error -show_entries stream=codec_name -of csv=p=0 {}",
            clip.display()
        ),
    );
    println!("{probe}");
    assert_eq!(probe.matches("truehd").count(), 1, "{probe}");
    assert_eq!(probe.matches("ac3").count(), 2, "{probe}");
    // Il TrueHD è senza perdita: decodificato, è identico.
    let md5 = |input: &str| ffmpeg(&dir, &format!("-i {input} -map 0:a:0 -f md5 -"));
    assert_eq!(md5("film.mkv"), md5(&clip.display().to_string()));
    for track in 0..3 {
        let end = silence_end(&clip, track);
        assert!((end - 2.0).abs() < 0.06, "traccia {track}: {end}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
