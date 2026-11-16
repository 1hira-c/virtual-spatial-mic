#!/usr/bin/env python3
"""Native PipeWire checks with private virtual fixtures; no hardware I/O.

The game-mix probe selects only a unique fixture node-name prefix. Fixtures
are not named VRChat, so they cannot enter a running VSM's VRChat recording.
"""
import argparse
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "out/linux/audio-check")
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    mixed = args.output / "mixed.f32"
    if mixed.exists():
        parser.error("Choose a fresh --output directory; mixed.f32 already exists")
    sink = f"vsm_verification_{os.getpid()}"
    prefix = f"{sink}.game"
    modules, children = [], []
    report = {"scope": prefix, "checks": [], "stages": {}}

    def stop(process):
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    def check(*command):
        result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=12)
        report["checks"].append({"command": command, "exit": result.returncode,
                                 "stdout": result.stdout, "stderr": result.stderr})
        result.check_returncode()

    def frame():
        return mixed.stat().st_size // 8 if mixed.exists() else 0

    def stage(name):
        time.sleep(0.45)
        begin = frame()
        time.sleep(0.65)
        report["stages"][name] = [begin, frame()]

    try:
        modules.append(subprocess.check_output([
            "pactl", "load-module", "module-null-sink", f"sink_name={sink}",
            "sink_properties=device.description=VSM-Verification-Only"], text=True).strip())
        modules.append(subprocess.check_output([
            "pactl", "load-module", "module-remap-source",
            f"master={sink}.monitor", f"source_name={sink}_source"], text=True).strip())
        with tempfile.TemporaryDirectory(prefix="vsm-audio-fixture-") as directory:
            def play(hz, node):
                path = Path(directory) / f"tone-{hz}.f32"
                if not path.exists():
                    second = b"".join(struct.pack("<ff", math.sin(2 * math.pi * hz * n / 48000) * 0.1,
                                               math.sin(2 * math.pi * hz * 1.5 * n / 48000) * 0.1)
                                      for n in range(48000))
                    path.write_bytes(second * 30)
                process = subprocess.Popen([
                    "pw-cat", "--playback", "--target", sink, "--format", "f32",
                    "--rate", "48000", "--channels", "2", "--raw", "--properties",
                    f'{{ application.name = "VSM Audio Fixture" node.name = "{node}" }}', str(path)],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                children.append(process)
                return process

            baseline = play(440, f"{sink}.baseline")
            time.sleep(0.5)
            check("target/debug/examples/linux-audio-check", "capture", f"{sink}_source")
            check("target/debug/examples/linux-audio-check", "monitor", sink)
            stop(baseline)
            play(3520, f"{sink}.unrelated")
            capture = subprocess.Popen([
                "target/debug/examples/linux-audio-check", "game-mix", prefix, str(mixed), "8"],
                cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            children.append(capture)
            stage("initial_no_streams")
            first = play(440, prefix)
            stage("one_stream")
            second = play(880, prefix)  # Duplicate node.name is intentional.
            stage("two_streams")
            stop(first)
            stage("second_only")
            stop(second)
            stage("no_streams")
            play(440, prefix)
            stage("recreated_stream")
            stdout, stderr = capture.communicate(timeout=12)
            report["capture_stderr"] = stderr
            assert capture.returncode == 0, stderr
            result = json.loads(stdout)
            report["capture"] = result
            assert result["capture"]["error"] is None
            assert 0 < result["first_capture_qpc_ns"] < result["last_capture_qpc_ns"] < result["now_qpc_ns"]
            counts = {row["streams"] for row in result["observations"]}
            assert {0, 1, 2}.issubset(counts), counts
            data = mixed.read_bytes()
            amplitudes = {}
            for name, (begin, end) in report["stages"].items():
                samples = list(struct.iter_unpack("<ff", data[begin * 8:end * 8]))
                if name in ("initial_no_streams", "no_streams"):
                    assert all(abs(x) < 0.0001 for pair in samples for x in pair), f"Unrelated audio during {name}"
                    continue
                assert len(samples) > 20000, (name, len(samples))
                amplitudes[name] = {}
                for channel, channel_name in enumerate(("left", "right")):
                    expected = {440, 880} if name == "two_streams" else {880} if name == "second_only" else {440}
                    expected = {hz * (1.5 if channel else 1) for hz in expected}
                    bands = {}
                    for hz in (440, 660, 880, 1320, 3520, 5280):
                        bands[hz] = 2 * abs(sum(pair[channel] * complex(math.cos(2 * math.pi * hz * k / 48000),
                                                                      math.sin(2 * math.pi * hz * k / 48000))
                                                 for k, pair in enumerate(samples))) / len(samples)
                        if hz in expected:
                            assert 0.085 < bands[hz] < 0.115, (name, channel_name, hz, bands)
                        else:
                            assert bands[hz] < 0.005, (name, channel_name, hz, bands)
                    amplitudes[name][channel_name] = bands
            report["amplitudes"] = amplitudes
            report["passed"] = True
            print(f"PASS: PipeWire input/monitor, 0→1→2→1→0→1 game streams, equal-level mixing, unrelated-audio exclusion; {args.output}")
    except BaseException as error:
        report["passed"] = False
        report["error"] = str(error)
        raise
    finally:
        for process in reversed(children):
            stop(process)
        for module in reversed(modules):
            subprocess.run(["pactl", "unload-module", module], check=True)
        (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
