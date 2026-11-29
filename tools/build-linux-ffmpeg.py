#!/usr/bin/env python3
"""Build isolated LGPL FFmpeg libraries for VSM; never modifies system packages."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tarfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
ARCHIVES = [
    ("ffmpeg-9.0.2.tar.xz", "https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz",
     "8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e"),
    ("nv-codec-headers-n13.0.19.0.tar.gz", "https://codeload.github.com/FFmpeg/nv-codec-headers/tar.gz/refs/tags/n13.0.19.0",
     "86d15d1a7c0ac73a0eafdfc57bebfeba7da8264595bf531cf4d8db1c22940116"),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", type=Path, default=ROOT / ".deps/ffmpeg-lgpl/install")
    parser.add_argument("--jobs", type=int, default=min(os.cpu_count() or 2, 8))
    parser.add_argument("--offline", action="store_true", help="require cached, hash-verified source archives")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    prefix = args.prefix.resolve()
    cache = ROOT / ".deps/ffmpeg-lgpl"
    source = cache / "source"
    source.mkdir(parents=True, exist_ok=True)
    for package in ("libva", "libva-drm", "libdrm", "openh264"):
        subprocess.run(["pkg-config", "--modversion", package], check=True)
    for filename, url, expected in ARCHIVES:
        archive = cache / filename
        if not archive.exists():
            if args.offline:
                parser.error(f"Missing cached archive: {archive}")
            temporary = archive.with_suffix(archive.suffix + ".download")
            with urllib.request.urlopen(url, timeout=60) as response, temporary.open("wb") as output:
                shutil.copyfileobj(response, output)
            temporary.replace(archive)
        actual = hashlib.sha256(archive.read_bytes()).hexdigest()
        if actual != expected:
            parser.error(f"Source checksum mismatch: {archive}: {actual}")
        with tarfile.open(archive) as bundle:
            bundle.extractall(source, filter="data")
    headers = source / "nv-codec-headers-n13.0.19.0"
    subprocess.run(["make", f"PREFIX={prefix}", "install"], cwd=headers, check=True)
    environment = dict(os.environ)
    environment["PKG_CONFIG_PATH"] = str(prefix / "lib/pkgconfig") + os.pathsep + environment.get("PKG_CONFIG_PATH", "")
    build = cache / "build"
    build.mkdir(exist_ok=True)
    configure = [str(source / "ffmpeg-9.0.2/configure"), f"--prefix={prefix}",
                 "--build-suffix=-vsm", "--disable-gpl", "--disable-nonfree", "--disable-version3",
                 "--enable-shared", "--disable-static", "--disable-autodetect", "--disable-everything",
                 "--disable-programs", "--disable-doc", "--disable-debug", "--disable-avdevice",
                 "--disable-avfilter", "--enable-swscale", "--enable-swresample",
                 "--enable-demuxer=mov,wav",
                 "--enable-decoder=h264,aac,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_f64le",
                 "--enable-vaapi", "--enable-libdrm", "--enable-ffnvcodec", "--enable-nvenc",
                 "--enable-libopenh264", "--enable-encoder=aac,h264_vaapi,h264_nvenc,libopenh264",
                 "--enable-muxer=mp4,ipod", "--enable-protocol=file",
                 f"--extra-ldflags=-Wl,-rpath,{shlex.quote(str(prefix / 'lib'))}"]
    if not shutil.which("nasm"):
        configure.append("--disable-x86asm")
    subprocess.run(configure, cwd=build, env=environment, check=True)
    subprocess.run(["make", f"-j{args.jobs}"], cwd=build, env=environment, check=True)
    subprocess.run(["make", "install"], cwd=build, env=environment, check=True)
    notices = prefix / "share/vsm-ffmpeg"
    notices.mkdir(parents=True, exist_ok=True)
    upstream = source / "ffmpeg-9.0.2"
    for name in ("COPYING.LGPLv2.1", "LICENSE.md"):
        shutil.copy2(upstream / name, notices / name)
    shutil.copy2(build / "config.h", notices / "config.h")
    shutil.copy2(headers / "include/ffnvcodec/nvEncodeAPI.h", notices / "nvEncodeAPI.h")
    (notices / "build.json").write_text(json.dumps({
        "version": "9.0.2", "license": "LGPL-2.1-or-later", "configure": configure,
        "sources": [{"file": file, "url": url, "sha256": digest} for file, url, digest in ARCHIVES],
        "source_archives": str(cache), "source_changes": "None; configuration only",
        "openh264": "System shared library, BSD-2-Clause; not included in this install",
    }, indent=2) + "\n")
    print(f"Built isolated LGPL FFmpeg: {prefix}")
    print("VSM uses this directory automatically. Override with VSM_FFMPEG_PREFIX if needed.")


if __name__ == "__main__":
    main()
