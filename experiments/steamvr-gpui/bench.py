"""Run only the development probe, with an owned-process timeout."""
import argparse
import json
from pathlib import Path
import statistics
import subprocess
import time

root = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser()
parser.add_argument("--seconds", type=int, default=600)
args = parser.parse_args()
if not 20 <= args.seconds <= 3600:
    parser.error("seconds must be 20..3600")
output = root / "out/steamvr-gpui"
stamp = time.strftime("%Y%m%d-%H%M%S")
report = output / f"soak-{stamp}.json"
binary = output / "target/release/vsm-steamvr-gpui-probe.exe"
command = [str(binary), "--self-test", "--seconds", str(args.seconds),
           "--snapshot-after", "90", "--report", str(report)]
with report.with_suffix(".stdout.log").open("wb") as stdout, report.with_suffix(".stderr.log").open("wb") as stderr:
    child = subprocess.Popen(command, cwd=root, stdout=stdout, stderr=stderr,
                             creationflags=subprocess.CREATE_NO_WINDOW)
    print(f"Probe PID {child.pid}; report {report}", flush=True)
    try:
        code = child.wait(timeout=args.seconds + 45)
    except subprocess.TimeoutExpired:
        child.kill()  # Only the process created above.
        child.wait()
        raise SystemExit("Probe exceeded its deadline; owned process stopped.")
if code != 0:
    raise SystemExit(f"Probe failed with exit {code}; inspect {report.with_suffix('.stderr.log')}")
data = json.loads(report.read_text(encoding="utf-8"))
metrics = data.get("metrics", data)
frames = metrics["frame_time_ms"]
ordered = sorted(frames)
summary = {
    "report": str(report), "exit_code": code,
    "fps": metrics["frames"] / metrics["elapsed_seconds"],
    "frame_cpu_ms_median": statistics.median(frames),
    "frame_cpu_ms_p95": ordered[int((len(ordered)-1)*.95)],
    "working_set_bytes_first_last": [metrics["memory_samples"][0], metrics["memory_samples"][-1]],
    "process_cpu_percent_max": max((s[1] for s in metrics["cpu_samples"]), default=None),
    "assertions": metrics["assertions"], "errors": metrics["errors"],
    "gpu_engine_utilization": "not measured",
    "scope": "Probe process only; CPU excludes WebView2 child processes. No SteamVR compositor test."
}
report.with_suffix(".summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
print(json.dumps(summary, indent=2), flush=True)
if (metrics["errors"] or len(metrics["assertions"]) != 10
        or not all(v for _, v in metrics["assertions"]) or not data["worker_joined"]):
    raise SystemExit(1)
