"""Prova temporanea: quando tsMuxeR si ferma con i sottotitoli SRT."""
import os, pathlib, subprocess, threading, time

root = pathlib.Path(os.environ["BDKING_TOOLS_DIR"])
FF = str(next(root.rglob("ffmpeg.exe")))
TS = str(next(root.rglob("tsMuxeR.exe")))
W = pathlib.Path(os.environ["RUNNER_TEMP"]) / "p"
W.mkdir()
os.chdir(W)
print(TS, flush=True)

def ff(*a):
    subprocess.run([FF, "-hide_banner", "-loglevel", "error", "-y", *a], check=True)

def t(s):
    return f"{int(s//3600):02}:{int(s//60%60):02}:{int(s%60):02},{int(s*1000%1000):03}"

def srt(name, lines):
    out = "".join(f"{i}\n{t(a)} --> {t(b)}\n{x}\n\n" for i, (a, b, x) in enumerate(lines, 1))
    pathlib.Path(name).write_text(out, encoding="utf-8")

DUR = 1200
ff("-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=24:duration=30", "-f", "lavfi", "-i",
   "sine=sample_rate=48000:duration=30", "-f", "lavfi", "-i", "anoisesrc=r=48000:d=30",
   "-map", "0", "-map", "1", "-map", "2", "-map", "1", "-c:v", "libx264", "-preset", "ultrafast",
   "-b:v", "6M", "-pix_fmt", "yuv420p", "-x264-params", "bluray-compat=1:keyint=24:slices=4:level=4.1",
   "-c:a", "ac3", "-ac", "6", "-b:a", "448k", "-c:a:1", "truehd", "-ac:a:1", "6", "-strict", "-2", "clip.mkv")
ff("-stream_loop", "-1", "-i", "clip.mkv", "-t", str(DUR), "-map", "0", "-c", "copy", "film.mkv")
print("film", os.path.getsize("film.mkv") / 1e9, "GB", flush=True)


ff("-i", "film.mkv", "-map", "0:2", "-c", "copy", "-f", "truehd", "t.thd", "-map", "0:2", "-c:a", "ac3", "-b:a", "640k", "-f", "ac3", "core.ac3",
   "-map", "0:1", "-c:a", "eac3", "-b:a", "448k", "e.mkv", "-map", "0:1", "-c:a", "eac3", "-b:a", "448k", "-f", "eac3", "e.ec3")
ff("-i", "film.mkv", "-t", "1200", "-map", "0:0", "-map", "0:1", "-c:v", "copy", "-c:a", "eac3", "-b:a", "448k", "eac3.mkv")

def interleave(thd, ac3, out):
    """Come eac3to: un fotogramma AC3 ogni 1536 campioni, tra le unita' TrueHD da 40 campioni."""
    a, b = pathlib.Path(thd).read_bytes(), pathlib.Path(ac3).read_bytes()
    pa = pb = units = frames = 0
    n = 2560
    with open(out, "wb") as f:
        while pa < len(a):
            if units * 40 >= frames * 1536 and pb < len(b):
                f.write(b[pb:pb+n]); pb += n; frames += 1
            size = (int.from_bytes(a[pa:pa+2], "big") & 0xfff) * 2
            f.write(a[pa:pa+size]); pa += size; units += 1
    print(out, "unita", units, "frame ac3", frames, "resto ac3", len(b) - pb, flush=True)
interleave("t.thd", "core.ac3", "mix.ac3")

V = 'V_MPEG4/ISO/AVC, "film.mkv", insertSEI, contSPS, fps=24, track=1'
def run(name, tracks, limit=240):
    pathlib.Path("m.meta").write_text("\n".join(
        ["MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500 --blu-ray", *tracks]) + "\n", encoding="utf-8")
    iso = W / "o.iso"
    iso.unlink(missing_ok=True)
    t0 = time.time()
    p = subprocess.Popen([TS, "m.meta", str(iso)], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, creationflags=0x08000040)
    ev = []
    def rd():
        while b := os.read(p.stdout.fileno(), 65536):
            ev.append((time.time() - t0, b, iso.stat().st_size if iso.exists() else 0))
    th = threading.Thread(target=rd); th.start()
    sizes = []
    while p.poll() is None and time.time() - t0 < limit:
        time.sleep(1)
        sizes.append(iso.stat().st_size >> 20 if iso.exists() else 0)
    timeout = p.poll() is None
    if timeout:
        p.kill()
    p.wait(); th.join()
    print(f"\n=== {name}: {'FERMATO' if timeout else p.returncode} in {time.time()-t0:.0f}s, "
          f"{len(ev)} letture, MB ogni 10s {sizes[::10]}", flush=True)
    text = b"".join(e[1] for e in ev).decode("utf-8", "replace")
    print([l for l in text.replace("\r", "\n").split("\n") if l.strip() and "% complete" not in l])
    last = -99
    for at, b, size in ev:
        if at - last > 8 or (at, b, size) == ev[-1]:
            last = at
            print(f"  {at:6.1f}s ISO {size>>20} MB, {len(b)} byte: ...{b[-40:]!r}")


def look():
    r = subprocess.run([FF.replace("ffmpeg.exe", "ffprobe.exe"), "-v", "error", "-show_entries",
        "stream=codec_name,channels,duration,start_time:format=duration", "-of", "csv", "bluray:" + str(W / "o.iso")], capture_output=True, text=True)
    print(r.stdout, r.stderr[:1500], flush=True)
run("due ac3", [V, 'A_AC3, "film.mkv", track=2', 'A_AC3, "film.mkv", track=4'], 60)
run("solo truehd da mkv", [V, 'A_AC3, "film.mkv", track=3'], 60)
run("truehd estratto", [V, 'A_AC3, "t.thd"'], 60)
run("truehd con ac3", [V, 'A_AC3, "mix.ac3", lang=fre, default'], 90); look()
ff("-i", "bluray:" + str(W / "o.iso"), "-map", "0:v", "-map", "0:a:0", "-t", "60", "-f", "null", "-") if (W / "o.iso").exists() else None
run("eac3 da mkv", ['V_MPEG4/ISO/AVC, "eac3.mkv", insertSEI, contSPS, fps=24, track=1', 'A_AC3, "eac3.mkv", track=2'], 60); look()
