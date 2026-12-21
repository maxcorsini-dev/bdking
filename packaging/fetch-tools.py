#!/usr/bin/env python3
"""Scarica gli strumenti esterni elencati in tools.toml per una piattaforma.

Uso:  python packaging/fetch-tools.py --platform windows|linux|macos

Il risultato va in packaging/tools-cache/<piattaforma>/<strumento>/, che
cargo-packager copia nella cartella `tools/` dell'installer.

Strumenti necessari sulla macchina di build: 7z (Windows, archivi .7z),
hdiutil (macOS, immagini .dmg). Gira nella CI di packaging.
"""

import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
EXE = {"windows": ".exe", "linux": "", "macos": ""}


def http_get(url: str, dest: Path) -> None:
    headers = {"User-Agent": "bdking-packaging"}
    token = os.environ.get("GITHUB_TOKEN")
    if token and "api.github.com" in url:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req) as r, open(dest, "wb") as f:
        shutil.copyfileobj(r, f)


def github_asset(repo: str, tag: str, pattern: str, work: Path) -> str:
    api = f"https://api.github.com/repos/{repo}/releases/" + ("latest" if tag == "latest" else f"tags/{tag}")
    meta = work / "release.json"
    http_get(api, meta)
    release = json.loads(meta.read_text())
    rx = re.compile(pattern)
    for asset in release["assets"]:
        if rx.search(asset["name"]):
            return asset["browser_download_url"]
    names = ", ".join(a["name"] for a in release["assets"])
    raise SystemExit(f"{repo}: nessun asset corrisponde a {pattern!r}. Disponibili: {names}")


def extract(archive: Path, out: Path) -> None:
    name = archive.name.lower()
    out.mkdir(parents=True, exist_ok=True)
    if name.endswith(".zip"):
        with zipfile.ZipFile(archive) as z:
            z.extractall(out)
    elif name.endswith((".tar.xz", ".tar.gz", ".tgz")):
        with tarfile.open(archive) as t:
            t.extractall(out, filter="data")
    elif name.endswith(".7z"):
        subprocess.run(["7z", "x", "-y", f"-o{out}", str(archive)], check=True, stdout=subprocess.DEVNULL)
    elif name.endswith(".dmg"):
        mount = out / "_mnt"
        mount.mkdir()
        # Alcune immagini mostrano una licenza da accettare: rispondiamo "Y".
        subprocess.run(
            ["hdiutil", "attach", "-nobrowse", "-noautoopen", "-mountpoint", str(mount), str(archive)],
            input=b"Y\n",
            check=True,
        )
        try:
            shutil.copytree(mount, out / "dmg", symlinks=True)
        finally:
            subprocess.run(["hdiutil", "detach", str(mount)], check=True)
    elif name.endswith(".appimage"):
        archive.chmod(archive.stat().st_mode | stat.S_IEXEC)
        subprocess.run([str(archive), "--appimage-extract"], cwd=out, check=True, stdout=subprocess.DEVNULL)
    else:
        # File singolo (ad esempio uno zip senza estensione da evermeet).
        try:
            with zipfile.ZipFile(archive) as z:
                z.extractall(out)
        except zipfile.BadZipFile:
            shutil.copy2(archive, out)


def find_binary(tree: Path, name: str, platform: str) -> Path | None:
    wanted = {f"{name}{EXE[platform]}".lower(), f"{name}64{EXE[platform]}".lower()}
    for p in sorted(tree.rglob("*")):
        if p.is_file() and p.name.lower() in wanted:
            return p
    return None


def fetch(tool: str, spec: dict, platform: str, dest_root: Path) -> None:
    source = spec.get(platform)
    if source is None:
        print(f"- {tool}: non disponibile per {platform}, salto")
        return
    dest = dest_root / tool
    if dest.exists():
        shutil.rmtree(dest)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        if "github" in source:
            urls = [github_asset(source["github"], source.get("tag", "latest"), source["asset"], work)]
        else:
            urls = [u.format(version=spec.get("version", "")) for u in source["urls"]]
        unpacked = work / "unpacked"
        for i, url in enumerate(urls):
            fname = url.rstrip("/").split("/")[-1].split("?")[0] or f"download{i}"
            archive = work / f"{i}-{fname}"
            print(f"- {tool}: scarico {url}")
            http_get(url, archive)
            extract(archive, unpacked / str(i))

        for binary in spec["binaries"]:
            found = find_binary(unpacked, binary, platform)
            if found is None:
                raise SystemExit(f"{tool}: {binary} non trovato nell'archivio")
            # Copiamo l'intera cartella dell'eseguibile: le build GPU e mkvmerge
            # hanno librerie accanto all'eseguibile.
            src_dir = found.parent
            shutil.copytree(src_dir, dest, dirs_exist_ok=True, symlinks=True)
            print(f"  {binary} -> {dest / found.name}")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--platform", choices=["windows", "linux", "macos"], required=True)
    ap.add_argument("--only", nargs="*", help="scarica solo questi strumenti")
    args = ap.parse_args()

    manifest = tomllib.loads((ROOT / "tools.toml").read_text())
    dest_root = ROOT / "tools-cache" / args.platform
    dest_root.mkdir(parents=True, exist_ok=True)
    failed = []
    for tool, spec in manifest.items():
        if args.only and tool not in args.only:
            continue
        try:
            fetch(tool, spec, args.platform, dest_root)
        except (SystemExit, Exception) as e:  # noqa: BLE001
            print(f"! {tool}: {e}", file=sys.stderr)
            if spec.get("required"):
                failed.append(tool)
    if failed:
        raise SystemExit(f"Strumenti obbligatori non scaricati: {', '.join(failed)}")


if __name__ == "__main__":
    main()
