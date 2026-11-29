#!/usr/bin/env python3
"""Build the Linux egui release, its corresponding sources and SHA256SUMS."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
import zipfile

import rust_notices

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"
PRODUCT = "vsm-egui"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
BASE = f"virtual-spatial-mic-{VERSION}-linux-x86_64"
SOURCES = f"{BASE}-sources.zip"
CODECS = ("avformat", "avcodec", "avutil", "swscale", "swresample")
RUNTIME = ("runtime-x86_64", "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64",
           "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d")
# The runtime build applies its bundled patch to this exact libfuse archive.
RUNTIME_SOURCES = [
    ("type2-runtime-dd6cebe.tar.gz", "https://codeload.github.com/AppImage/type2-runtime/tar.gz/dd6cebedcbddde9c82f89b011e8e1d40b6e43868",
     "f5fec23be76e50e2445ed2d018bac49b367490fc483c62c4637e99ec705d27ba"),
    ("fuse-3.15.0.tar.xz", "https://github.com/libfuse/libfuse/releases/download/fuse-3.15.0/fuse-3.15.0.tar.xz",
     "70589cfd5e1cff7ccd6ac91c86c01be340b227285c5e200baa284e401eea2ca0"),
    ("squashfuse-0.5.2.tar.gz", "https://codeload.github.com/vasi/squashfuse/tar.gz/refs/tags/0.5.2",
     "db0238c5981dabbd80ee09ae15387f390091668ca060a7bc38047912491443d3"),
]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checked(path, digest):
    if sha256(path) != digest:
        raise ValueError(f"SHA-256 mismatch: {path.name}")
    return path


def cached(cache, pin, offline):
    name, url, digest = pin
    path = cache / name
    if not path.exists():
        if offline:
            raise FileNotFoundError(f"Missing cached AppImage input: {path}")
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cache) as temporary:
            download = Path(temporary) / name
            with urllib.request.urlopen(url, timeout=60) as response, download.open("wb") as output:
                shutil.copyfileobj(response, output)
            checked(download, digest).replace(path)
    return checked(path, digest)


def output(*command, **kwargs):
    return subprocess.check_output(command, cwd=ROOT, text=True, **kwargs).strip()


def linked_libraries(executable, environment):
    listing = output("ldd", executable, env=environment)
    if "not found" in listing:
        raise RuntimeError(f"Unresolved libraries for {executable.name}:\n{listing}")
    return dict(re.findall(r"^\s*(\S+) => (/.+?) \(0x[0-9a-fA-F]+\)", listing, re.MULTILINE))


def build_binary():
    messages = output("cargo", "build", "--locked", "--release", "-p", PRODUCT,
                      "--message-format=json-render-diagnostics")
    for line in messages.splitlines():
        artifact = json.loads(line)
        if (artifact["reason"] == "compiler-artifact" and artifact["target"]["name"] == PRODUCT
                and artifact.get("executable")):
            return Path(artifact["executable"])
    raise RuntimeError("Cargo did not report the vsm-egui release executable")


def stage_app(app, executable, prefix):
    binary = app / "usr/bin" / PRODUCT
    lib = app / "usr/lib"
    binary.parent.mkdir(parents=True)
    lib.mkdir()
    subprocess.run(["objcopy", "--strip-all", executable, binary], check=True)
    subprocess.run(["patchelf", "--set-rpath", "$ORIGIN/../lib", binary], check=True)
    native = prefix / "lib"
    environment = dict(os.environ, LC_ALL="C", LD_LIBRARY_PATH=str(native))
    linked = linked_libraries(native / "libavcodec-vsm.so", environment)
    openh264, = [Path(path) for name, path in linked.items() if re.fullmatch(r"libopenh264\.so\.\d+", name)]
    for source in [*(native / f"lib{name}-vsm.so" for name in CODECS), openh264]:
        soname = output("patchelf", "--print-soname", source)
        if not soname or Path(soname).name != soname:
            raise ValueError(f"Invalid library SONAME in {source}")
        shutil.copy2(source, lib / soname)
        subprocess.run(["patchelf", "--set-rpath", "$ORIGIN", lib / soname], check=True)

    environment.pop("LD_LIBRARY_PATH")
    linked = linked_libraries(binary, environment)
    for path in lib.iterdir():
        if Path(linked.get(path.name, "")).resolve() != path:
            raise RuntimeError(f"The executable did not resolve the bundled {path.name}")
    for path in [binary, *lib.iterdir()]:
        versions = re.findall(r"\bGLIBC_(\d+)\.(\d+)", output("readelf", "-WV", path))
        if max((int(major), int(minor)) for major, minor in versions) > (2, 39):
            raise RuntimeError(f"{path.name} requires newer glibc than Ubuntu 24.04. Build on the supported baseline.")

    (app / "AppRun").symlink_to(binary.relative_to(app))
    app_id = "net.1hira.virtual-spatial-mic"
    icon = app / f"usr/share/icons/hicolor/256x256/apps/{app_id}.png"
    icon.parent.mkdir(parents=True)
    shutil.copy2(ROOT / "apps/desktop/src-tauri/icons/icon.png", icon)
    (app / icon.name).symlink_to(icon.relative_to(app))
    (app / ".DirIcon").symlink_to(icon.name)
    desktop = app / f"usr/share/applications/{app_id}.desktop"
    desktop.parent.mkdir(parents=True)
    desktop.write_text(f"[Desktop Entry]\nType=Application\nName=Virtual Spatial Mic\n"
                       f"Exec={PRODUCT}\nIcon={app_id}\nCategories=AudioVideo;Audio;Recorder;\nTerminal=false\n")
    (app / desktop.name).symlink_to(desktop.relative_to(app))


def add_sources(assets, doc, prefix, cache, offline, work):
    ffmpeg_doc = prefix / "share/vsm-ffmpeg"
    info = json.loads((ffmpeg_doc / "build.json").read_text())
    ffmpeg_cache = Path(info.pop("source_archives"))
    info["configure"][0] = "./configure"
    info["openh264"] = "The AppImage includes the OpenH264 shared library used by libavcodec (BSD-2-Clause)."
    mpl = work / "mpl-sources.zip"
    subprocess.run([sys.executable, ROOT / "tools/package_sources.py", "--target", TARGET,
                    "--product", PRODUCT, "--output", mpl], cwd=ROOT, check=True)
    with zipfile.ZipFile(assets / SOURCES, "w") as archive:
        archive.write(mpl, mpl.name)
        for entry in info["sources"]:
            file = checked(ffmpeg_cache / entry["file"], entry["sha256"])
            archive.write(file, f"ffmpeg/{file.name}")
        archive.writestr("ffmpeg/build.json", json.dumps(info, indent=2) + "\n")
        for name in ("config.h", "COPYING.LGPLv2.1", "LICENSE.md"):
            archive.write(ffmpeg_doc / name, f"ffmpeg/{name}")
        archive.write(ROOT / "tools/build-linux-ffmpeg.py", "tools/build-linux-ffmpeg.py")
        for pin in RUNTIME_SOURCES:
            file = cached(cache, pin, offline)
            archive.write(file, f"appimage/{file.name}")
        archive.write(ROOT / "docs/third-party/AppImage-runtime-NOTICES.txt", "appimage/NOTICES.txt")
        archive.writestr("README.txt", (
            "The ffmpeg directory contains the exact unmodified FFmpeg and nv-codec-headers sources,\n"
            "configuration and licenses. Place the two archives under .deps/ffmpeg-lgpl in a checkout\n"
            "of this release and run python3 tools/build-linux-ffmpeg.py --offline.\n"
            "mpl-sources.zip contains the original Cargo.lock-verified MPL crates for Linux x86_64.\n"
            "The appimage directory contains the runtime's source, libfuse and squashfuse. Its\n"
            "scripts/common/install-dependencies.sh applies patches/libfuse/mount.c.diff. See BUILD.md\n"
            "in the runtime source to rebuild with modified libfuse and tools/build-appimage.py\n"
            "in the VSM source for how the runtime is joined to the SquashFS payload.\n"))
    text = (f"Virtual Spatial Mic {VERSION} (Linux x86_64)\n"
            f"https://github.com/1hira-c/virtual-spatial-mic/releases/tag/v{VERSION}\n"
            f"Corresponding sources: {SOURCES}\nSHA-256: {sha256(assets / SOURCES)}\n\n"
            "This app dynamically links FFmpeg (LGPL-2.1-or-later). To use modified libraries,\n"
            "run the AppImage with --appimage-extract, replace the matching shared libraries in\n"
            "squashfs-root/usr/lib, then run squashfs-root/AppRun. Licenses are in this directory.\n")
    (doc / "SOURCE.txt").write_text(text)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "out/releases" / VERSION)
    parser.add_argument("--offline", action="store_true", help="use cached Rust and AppImage dependencies")
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        parser.error("Build on x86_64 Linux")
    if args.offline:
        os.environ["CARGO_NET_OFFLINE"] = "true"
    dest = args.output.resolve()
    if dest.exists():
        parser.error(f"Choose a new output directory: {dest}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    prefix = Path(os.environ.get("VSM_FFMPEG_PREFIX", ROOT / ".deps/ffmpeg-lgpl/install")).resolve()
    cache = ROOT / ".deps/appimage"
    runtime = cached(cache, RUNTIME, args.offline)
    executable = build_binary()
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".vsm-package-") as folder:
        work = Path(folder)
        app, assets = work / "VirtualSpatialMic.AppDir", work / "assets"
        assets.mkdir()
        stage_app(app, executable, prefix)
        doc = app / "usr/share/doc/virtual-spatial-mic"
        doc.mkdir(parents=True)
        rust_notices.generate(doc, product=PRODUCT, target=TARGET)
        for name in ("MPL-2.0.txt", "Apache-2.0.txt", "SADIE-II-NOTICE.txt", "libmysofa-BSD-3-Clause.txt",
                     "OpenVR-BSD-3-Clause.txt", "FFmpeg-LGPL-2.1.txt", "OpenH264-BSD-2-Clause.txt",
                     "AppImage-runtime-NOTICES.txt"):
            shutil.copy2(ROOT / "docs/third-party" / name, doc)
        shutil.copy2(ROOT / "LICENSE", doc)
        shutil.copy2(ROOT / "crates/vsm-ui/assets/OFL.txt", doc)
        shutil.copy2(ROOT / "crates/vsm-ui/assets/README.md", doc / "fonts.md")
        shutil.copy2(prefix / "share/vsm-ffmpeg/nvEncodeAPI.h", doc)
        add_sources(assets, doc, prefix, cache, args.offline, work)
        image = assets / f"{BASE}.AppImage"
        subprocess.run(["mksquashfs", app, image, "-offset", str(runtime.stat().st_size),
                        "-noappend", "-all-root", "-comp", "zstd", "-no-progress"], check=True)
        with image.open("r+b") as target, runtime.open("rb") as header:
            shutil.copyfileobj(header, target)
        image.chmod(0o755)
        if output(image, "--appimage-extract-and-run", "--version", env=dict(os.environ, LD_LIBRARY_PATH="")) != f"Virtual Spatial Mic {VERSION}":
            raise RuntimeError("Packaged executable version check failed")
        (assets / "SHA256SUMS").write_text("".join(f"{sha256(p)}  {p.name}\n" for p in sorted(assets.iterdir())))
        assets.rename(dest)
    print(f"Release files: {dest}")


if __name__ == "__main__":
    main()
