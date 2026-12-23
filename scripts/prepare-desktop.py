#!/usr/bin/env python3
"""Prepare the native FFmpeg sidecar; Python is only needed on the build machine."""
import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys


ROOT = Path(__file__).resolve().parent.parent
TOOLS = ROOT / ".tools" / "ffmpeg"
BINARIES = ROOT / "desktop" / "binaries"
NOTICES = ROOT / "desktop" / "resources" / "third-party"


def run(command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True).stdout


def bundled_binary(target):
    patterns = {
        "aarch64-apple-darwin": "ffmpeg-macos-aarch64-*",
        "x86_64-apple-darwin": "ffmpeg-macos-x86_64-*",
        "x86_64-pc-windows-msvc": "ffmpeg-win-x86_64-*.exe",
    }
    if target not in patterns:
        raise RuntimeError("Packaging supports native macOS arm64/x64 and Windows x64 builds.")
    found = sorted((TOOLS / "imageio_ffmpeg" / "binaries").glob(patterns[target]))
    if not found:
        subprocess.run([sys.executable, "-m", "pip", "install", "--upgrade", "--target",
                        str(TOOLS), "imageio-ffmpeg==0.6.0"], check=True)
        found = sorted((TOOLS / "imageio_ffmpeg" / "binaries").glob(patterns[target]))
    if len(found) != 1:
        raise RuntimeError("No unambiguous FFmpeg binary matches the native Rust target: " + target)
    return found[0]


def main():
    target = run(["rustc", "--print", "host-tuple"]).strip()
    override = os.environ.get("STORYFORGE_FFMPEG")
    source = Path(override).expanduser().resolve() if override else bundled_binary(target)
    if not source.is_file():
        raise RuntimeError("STORYFORGE_FFMPEG must name an existing executable file.")
    version = run([str(source), "-version"])
    encoders = run([str(source), "-hide_banner", "-encoders"])
    if "libx264" not in encoders:
        raise RuntimeError("The bundled FFmpeg needs the libx264 encoder used by chapter composition.")
    suffix = ".exe" if target.endswith("windows-msvc") else ""
    BINARIES.mkdir(parents=True, exist_ok=True)
    NOTICES.mkdir(parents=True, exist_ok=True)
    destination = BINARIES / ("ffmpeg-" + target + suffix)
    if source.resolve() != destination.resolve():
        shutil.copy2(source, destination)
    if not suffix:
        destination.chmod(destination.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    (NOTICES / "FFmpeg-license-and-build.txt").write_text(
        run([str(source), "-L"]) + "\n\n" + run([str(source), "-buildconf"]), encoding="utf-8")
    origin = ("Build supplied through STORYFORGE_FFMPEG." if override else
              "Unmodified native binary from the imageio-ffmpeg 0.6.0 wheel.\n"
              "Package: https://pypi.org/project/imageio-ffmpeg/0.6.0/\n"
              "Packaging sources: https://github.com/imageio/imageio-ffmpeg/tree/v0.6.0")
    (NOTICES / "FFmpeg-origin.txt").write_text(
        origin + "\nFFmpeg upstream: https://ffmpeg.org/\n"
        "FFmpeg source: https://github.com/FFmpeg/FFmpeg\n"
        "Target: " + target + "\nSource binary SHA-256: " + hashlib.sha256(source.read_bytes()).hexdigest()
        + "\n\n" + version, encoding="utf-8")
    for license_path in TOOLS.glob("imageio_ffmpeg-*.dist-info/LICENSE"):
        shutil.copy2(license_path, NOTICES / "imageio-ffmpeg-LICENSE.txt")
    print("Prepared desktop FFmpeg for " + target)
    print(destination)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, subprocess.CalledProcessError, OSError) as error:
        print("Desktop preparation failed: " + str(error), file=sys.stderr)
        sys.exit(1)
