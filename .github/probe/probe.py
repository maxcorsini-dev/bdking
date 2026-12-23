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

DUR = 6114
ff("-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=24:duration=30", "-f", "lavfi", "-i",
   "sine=sample_rate=48000:duration=30", "-f", "lavfi", "-i", "anoisesrc=r=48000:d=30",
   "-map", "0", "-map", "1", "-map", "2", "-map", "1", "-c:v", "libx264", "-preset", "ultrafast",
   "-b:v", "6M", "-pix_fmt", "yuv420p", "-x264-params", "bluray-compat=1:keyint=24:slices=4:level=4.1",
   "-c:a", "ac3", "-ac", "6", "-b:a", "448k", "-c:a:1", "truehd", "-ac:a:1", "6", "-strict", "-2", "clip.mkv")
ff("-stream_loop", "-1", "-i", "clip.mkv", "-t", str(DUR), "-map", "0", "-c", "copy", "film.mkv")
print("film", os.path.getsize("film.mkv") / 1e9, "GB", flush=True)

full = [(s, s + 2.5, f"Riga normale numero {s}\nseconda riga") for s in range(30, DUR - 60, 5)]
srt("full.srt", full)
srt("full2.srt", full)
srt("sparse_early.srt", [(40, 43, "Uno"), (90, 93, "Due"), (3000, 3003, "Tre")])
srt("sparse_late.srt", [(2400, 2403, "Uno"), (5000, 5003, "Due")])
srt("one_early.srt", [(40, 43, "Uno")])
pathlib.Path("empty.srt").write_text("")
srt("tags.srt", [(40, 43, "{\\an8}<font color=\"#ffff00\"><i>Uno</i></font>"), (43, 46, "<i>Due"), (45, 50, ""), (60, 60, "Tre")])

V = 'V_MPEG4/ISO/AVC, "film.mkv", insertSEI, contSPS, fps=24, track=1'
A = ['A_AC3, "film.mkv", track=2, lang=ita, default', 'A_AC3, "film.mkv", track=3, lang=fre',
     'A_AC3, "film.mkv", track=4, lang=fre']
def sub(f):
    return (f'S_TEXT/UTF8, "{f}", font-name="Arial", font-size=55, font-color=0xffffffff, '
            'bottom-offset=60, font-border=4, text-align=center, video-width=1920, video-height=1080, fps=24, lang=ita')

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

run("solo audio e video", [V, *A])
run("due sub normali", [V, *A, sub("full.srt"), sub("full2.srt")])
run("tre sub, forzati presto", [V, *A, sub("full.srt"), sub("full2.srt"), sub("sparse_early.srt")])
run("tre sub, forzati tardi", [V, *A, sub("full.srt"), sub("full2.srt"), sub("sparse_late.srt")])
run("forzati una riga", [V, A[0], sub("one_early.srt")])
run("forzati tardi da soli", [V, A[0], sub("sparse_late.srt")])
run("vuoto", [V, A[0], sub("empty.srt")])
run("tag", [V, A[0], sub("tags.srt")])
