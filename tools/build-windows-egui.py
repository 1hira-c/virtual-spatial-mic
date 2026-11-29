#!/usr/bin/env python3
"""Build the Windows x64 egui distribution and its corresponding sources."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import zipfile

import rust_notices

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
MSVC = "x86_64-pc-windows-msvc"
LLVM = "x86_64-pc-windows-gnullvm"
BASE = f"virtual-spatial-mic-{VERSION}"
SOURCE_URL = f"https://github.com/1hira-c/virtual-spatial-mic/tree/v{VERSION}"
BINARIES = {"vsm-egui": "vsm.exe", "vsm-native": "vsm-native.exe"}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build(target):
    env = os.environ.copy()
    target_flags = "CARGO_TARGET_" + target.upper().replace("-", "_") + "_RUSTFLAGS"
    if "CARGO_ENCODED_RUSTFLAGS" in env:
        flags = list(filter(None, env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")))
    else:
        flags = env.get("RUSTFLAGS", env.get(target_flags, "")).split()
    if target == MSVC:
        flags.extend(["-C", "target-feature=+crt-static"])
    for path, replacement in ((Path.home(), "/build/user"), (ROOT, "/virtual-spatial-mic")):
        for spelling in dict.fromkeys((str(path), path.as_posix())):
            flags.append(f"--remap-path-prefix={spelling}={replacement}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    messages = subprocess.check_output([
        "cargo", "build", "--locked", "--release", "--target", target, "-p", "vsm-egui", "-p", "vsm-core",
        "--message-format=json-render-diagnostics"], cwd=ROOT, env=env, encoding="utf-8")
    binaries = {}
    for line in messages.splitlines():
        item = json.loads(line)
        if item["reason"] == "compiler-artifact" and item.get("executable") and item["target"]["name"] in BINARIES:
            binaries[item["target"]["name"]] = Path(item["executable"])
    if binaries.keys() != BINARIES.keys():
        raise RuntimeError("Cargo did not produce the Windows GUI and CLI")
    return binaries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "out/windows-release" / VERSION)
    parser.add_argument("--target", choices=[MSVC, LLVM], default=MSVC)
    parser.add_argument("--llvm-mingw", type=Path, help="toolchain used to link a gnullvm build")
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    if args.target == LLVM and not args.llvm_mingw:
        parser.error("--llvm-mingw is required to include the MinGW runtime notices")
    if args.target == LLVM:
        args.llvm_mingw = args.llvm_mingw.resolve()
        compiler = "x86_64-w64-mingw32-clang" + (".exe" if sys.platform == "win32" else "")
        os.environ["CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER"] = str(args.llvm_mingw / "bin" / compiler)
        os.environ["PATH"] = str(args.llvm_mingw / "bin") + os.pathsep + os.environ["PATH"]
    dest = args.output.resolve()
    if dest.exists():
        parser.error(f"Choose a new output directory: {dest}")
    if args.offline:
        os.environ["CARGO_NET_OFFLINE"] = "true"
    dest.parent.mkdir(parents=True, exist_ok=True)
    binaries = build(args.target)
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".vsm-windows-") as folder:
        work = Path(folder)
        assets = work / "assets"
        assets.mkdir()
        notices = work / "licenses"
        rust_notices.generate(notices, product="vsm-egui", target=args.target)
        sources = assets / f"{BASE}-windows-x64-sources.zip"
        subprocess.run([sys.executable, ROOT / "tools/package_sources.py", "--product", "vsm-egui",
                        "--target", args.target, "--output", sources], cwd=ROOT, check=True)
        product = assets / f"{BASE}-standalone-windows-x64.zip"
        app = "Virtual Spatial Mic/"
        with zipfile.ZipFile(product, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name, path in binaries.items():
                archive.write(path, app + BINARIES[name])
            archive.write(ROOT / "LICENSE", app + "LICENSE")
            for path in sorted(notices.iterdir()):
                archive.write(path, app + "licenses/" + path.name)
            for name in ("MPL-2.0.txt", "Apache-2.0.txt", "SADIE-II-NOTICE.txt",
                         "libmysofa-BSD-3-Clause.txt", "OpenVR-BSD-3-Clause.txt",
                         "Spout-BSD-2-Clause.txt", "Spout-NOTICE.txt"):
                archive.write(ROOT / "docs/third-party" / name, app + "licenses/" + name)
            archive.write(ROOT / "crates/vsm-ui/assets/OFL.txt", app + "licenses/OFL.txt")
            archive.write(ROOT / "crates/vsm-ui/assets/README.md", app + "licenses/fonts.md")
            if args.target == LLVM:
                prefix = args.llvm_mingw / "x86_64-w64-mingw32"
                archive.write(prefix / "bin/libunwind.dll", app + "libunwind.dll")
                archive.write(args.llvm_mingw / "LICENSE.TXT", app + "licenses/LLVM.txt")
                for name in ("COPYING", "COPYING.MinGW-w64-runtime.txt", "COPYING.MinGW-w64.txt",
                             "COPYING.winpthreads.txt", "COPYING.winstorecompat.txt"):
                    archive.write(prefix / "share/mingw32" / name, app + "licenses/MinGW-w64/" + name)
            archive.writestr(app + "README.txt", (
                f"Virtual Spatial Mic {VERSION} for Windows x64\n\n"
                "フォルダーを展開して vsm.exe を起動します。SteamVRパネルは「設定」→「VR」で有効にできます。\n"
                f"導入と操作: {SOURCE_URL}/docs/getting-started.md\n"
                "vsm-native.exe は保存済み収録の検査・再処理用コマンドです。\n"))
            archive.writestr(app + "SOURCE.txt", (
                f"Virtual Spatial Mic {VERSION} ({args.target})\n{SOURCE_URL}\n"
                f"MPL-2.0 covered sources: {sources.name}\nSHA-256: {sha256(sources)}\n"))
        if sys.platform == "win32":
            with zipfile.ZipFile(product) as archive:
                archive.extractall(work / "verify")
            version = subprocess.check_output([work / "verify" / app / "vsm.exe", "--version"], encoding="utf-8").strip()
            if version != f"Virtual Spatial Mic {VERSION}":
                raise RuntimeError(f"Unexpected packaged GUI version: {version}")
        (assets / "SHA256SUMS").write_text(
            "".join(f"{sha256(p)}  {p.name}\n" for p in sorted((product, sources))), encoding="ascii", newline="\n")
        assets.rename(dest)
    print(f"Release files: {dest}")


if __name__ == "__main__":
    main()
