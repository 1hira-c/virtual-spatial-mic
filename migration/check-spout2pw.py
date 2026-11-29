#!/usr/bin/env python3
"""Real Proton -> Spout2 -> Spout2PW -> VSM -> MP4 integration check.

Pass a dedicated SDK sample exe, never VRChat.exe. Does not touch Steam launch
options or an existing game prefix. Does not record a microphone.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import shutil
import time

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--proton", type=Path, required=True, help="Proton directory containing proton and files/bin/wineserver")
    parser.add_argument("--bridge", type=Path, required=True, help="Spout2PW directory containing spout2pw.sh")
    parser.add_argument("--sender", type=Path, required=True, help="official SDK sender exe")
    parser.add_argument("--steam", type=Path, default=Path.home() / ".local/share/Steam")
    parser.add_argument("--name", default="WinSpoutDX sender")
    parser.add_argument("--app-name", help="optional SPOUT2PW_APPNAME override; default tests the unmodified bridge namespace")
    parser.add_argument("--gui", action="store_true", help="also test the debug GUI; creates a private SDK sender copy named VRCSender1")
    parser.add_argument("--output", type=Path, default=ROOT / "out/linux/spout2pw-check")
    args = parser.parse_args()
    for key in ("proton", "bridge", "sender", "steam", "output"):
        setattr(args, key, getattr(args, key).resolve())
    if args.sender.name.lower() == "vrchat.exe":
        parser.error("Use a dedicated SDK sample, not VRChat.exe")
    prefix = ROOT / ".deps/vsm-spout2pw-check-prefix"
    marker = prefix / ".vsm-isolated-test-prefix"
    if prefix.exists() and not marker.exists():
        parser.error(f"Refusing an existing unmarked prefix: {prefix}")
    prefix.mkdir(parents=True, exist_ok=True)
    marker.touch()
    args.output.mkdir(parents=True, exist_ok=True)
    for name in ("record.mp4", "handoff.mp4", "disconnect.mp4", "reconnected.mp4"):
        if (args.output / name).exists():
            parser.error(f"Output already exists; choose a new --output directory: {name}")
    if args.gui:
        original = args.sender.read_bytes()
        old = b"WinSpoutDX sender\0"
        if args.sender.name != "WindowsSender.exe" or original.count(old) != 1:
            parser.error("--gui requires the official SDK WindowsSender.exe with its original sender-name literal")
        fixture = args.output / "sender-fixture"
        fixture.mkdir(exist_ok=True)
        replacement = b"VRCSender1\0".ljust(len(old), b"\0")
        modified = original.replace(old, replacement)
        (fixture / args.sender.name).write_bytes(modified)
        for resource in args.sender.parent.iterdir():
            if resource.suffix.lower() in (".dll", ".bmp"):
                shutil.copy2(resource, fixture / resource.name)
        (fixture / "fixture.json").write_text(json.dumps({
            "source": str(args.sender), "modification": "Only the sender-name literal is replaced with VRCSender1. This fixture is not VRChat.",
            "original_sha256": hashlib.sha256(original).hexdigest(), "fixture_sha256": hashlib.sha256(modified).hexdigest(),
        }, indent=2) + "\n")
        args.sender = fixture / args.sender.name
        args.name = "VRCSender1"
    probe = ROOT / "target/debug/examples/linux-video-check"
    env = {**os.environ, "STEAM_COMPAT_CLIENT_INSTALL_PATH": str(args.steam),
           "STEAM_COMPAT_DATA_PATH": str(prefix), "STEAM_COMPAT_TOOL_PATHS": str(args.proton),
           "WINEPREFIX": str(prefix / "pfx"), "WINEDEBUG": "-all",
           "WINEDLLPATH": str(args.bridge / "spout2pw-dlls"), "SPOUT2PW_INSTANCE": "vsm-isolated-smoke"}
    env.pop("SPOUT2PW_APPNAME", None)
    if args.app_name:
        env["SPOUT2PW_APPNAME"] = args.app_name
    processes = []
    handles = []

    def stop_prefix():
        subprocess.run([str(args.proton / "files/bin/wineserver"), "-k"], env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)

    def check(*command, timeout=30):
        with (args.output / "commands.log").open("a") as log:
            log.write("Command: " + repr([str(v) for v in command]) + "\n")
            log.flush()
            return subprocess.check_output([str(v) for v in command], cwd=ROOT, env=env,
                                           text=True, stderr=log, timeout=timeout)

    def launch(index):
        log = (args.output / f"proton-{index}.log").open("w")
        handles.append(log)
        process = subprocess.Popen([str(args.bridge / "spout2pw.sh"), "-quiet",
                                    str(args.proton / "proton"), "run", str(args.sender)],
                                   cwd=ROOT, env=env, stdout=log, stderr=log)
        processes.append(process)
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"Proton/bridge exited; inspect {log.name}")
            if any(s["name"] == args.name for s in json.loads(check(probe, "senders"))):
                return
            time.sleep(0.2)
        raise TimeoutError("No Spout2PW sender appeared in 60 seconds")

    def decode(path):
        metadata = json.loads(check("ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", path))
        codecs = [stream["codec_name"] for stream in metadata["streams"]]
        assert codecs == ["h264", "aac"], codecs
        check("ffmpeg", "-v", "error", "-i", path, "-f", "null", "-")
        return float(metadata["format"]["duration"])

    reports = {}
    try:
        if any(sender["name"] == args.name for sender in json.loads(check(probe, "senders"))):
            parser.error(f"A sender named {args.name!r} already exists; use an isolated sender name")
        init = (args.output / "proton-init.log").open("w")
        handles.append(init)
        subprocess.run([str(args.proton / "proton"), "run", "cmd.exe", "/c", "exit"],
                       cwd=ROOT, env=env, stdout=init, stderr=init, check=True, timeout=60)
        launch(1)
        if args.gui:
            gui = args.output / "gui"
            reports["gui"] = {"output": str(gui), "result": check(
                "node", ROOT / "migration/check-linux-gui.mjs", "--sender", args.name, "--output", gui, timeout=120)}
        reports["preview"] = check(probe, "preview", args.name, "2", args.output / "frame.ppm")
        reports["handoff"] = json.loads(check(probe, "handoff", args.output / "handoff.mp4", args.name))
        decode(args.output / "handoff.mp4")
        reports["record"] = json.loads(check(probe, "record", args.output / "record.mp4", "3", args.name))
        assert abs(decode(args.output / "record.mp4") - 3) < 0.002
        log = (args.output / "disconnect.log").open("w")
        handles.append(log)
        recording = subprocess.Popen([str(probe), "record", str(args.output / "disconnect.mp4"), "5", args.name],
                                     cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=log, text=True)
        processes.append(recording)
        time.sleep(1.5)
        stop_prefix()
        report, _ = recording.communicate(timeout=15)
        assert recording.returncode == 0
        reports["disconnect"] = json.loads(report)
        assert reports["disconnect"]["warning"] == "Spout映像送信元が終了しました"
        assert decode(args.output / "disconnect.mp4") < 3
        assert not any(sender["name"] == args.name for sender in json.loads(check(probe, "senders")))
        launch(2)
        reports["reconnected"] = json.loads(check(probe, "record", args.output / "reconnected.mp4", "1", args.name))
        assert abs(decode(args.output / "reconnected.mp4") - 1) < 0.002
        (args.output / "report.json").write_text(json.dumps(reports, ensure_ascii=False, indent=2) + "\n")
        print(f"PASS: real Spout2/PipeWire preview, preview-to-recording handoff, MP4 decode, sender shutdown and reconnection; {args.output}")
    finally:
        stop_prefix()
        for process in processes:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        for handle in handles:
            handle.close()


if __name__ == "__main__":
    main()
