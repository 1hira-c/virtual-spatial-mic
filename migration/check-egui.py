#!/usr/bin/env python3
"""Run the native egui UI against isolated synthetic capture; never opens a microphone."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import signal
import sys
import threading
import shlex
import base64
import struct

ROOT = Path(__file__).resolve().parents[1]

def synthetic_pose_events(path: Path):
    """Feed the same mouth/camera protocol as the core fixtures, without OSC I/O."""
    rows = []
    def snapshot(address, value, at, kind):
        rows.append({'kind': 'snapshot', 'address': address, 'receive_time_ns': at,
                     'request_start_ns': max(0, at - 1),
                     'body': json.dumps({'FULL_PATH': address, 'TYPE': kind, 'ACCESS': 1, 'VALUE': [value]})})
    snapshot('/avatar/parameters/MuteSelf', False, 0, 'F')
    snapshot('/avatar/parameters/VBS/Ref/ProbeVersion', 2, 0, 'i')
    def osc_string(value):
        data = value.encode() + b'\0'
        return data + b'\0' * (-len(data) % 4)
    packet = osc_string('/usercamera/Pose') + osc_string(',ffffff') + struct.pack('>6f', 0, 1.6, 0, 0, 0, 0)
    rows.append({'kind': 'udp', 'receive_time_ns': 100_000_000, 'datagram_base64': base64.b64encode(packet).decode()})
    for index in range(600):
        at = (index + 1) * 100_000_000
        for axis, value in zip('xyz', [0.75 if (index // 10) % 2 == 0 else -0.75, 1.6, 0.5]):
            address = '/avatar/parameters/VBS/Ref/mouth/p/' + axis
            snapshot(address, 1 - abs(value) / 1000, at, 'f')
            snapshot(address + '+', 2 * value / 1000 if value > 0 else 0, at, 'f')
    path.write_text('\n'.join(json.dumps(row) for row in rows) + '\n', encoding='utf-8')

def main():
    windows = sys.platform == 'win32'
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, help='Use this built vsm-egui executable')
    parser.add_argument('--display', help='Linux X11 display (default :1)')
    parser.add_argument('--wayland', help='Linux Wayland display')
    parser.add_argument('--backend', choices=['vulkan', 'opengl', 'dx12'] if windows else ['vulkan', 'opengl'])
    parser.add_argument('--power', choices=['low', 'high'])
    parser.add_argument('--debug', action='store_true', help='Capture this test process stack after 15 seconds')
    parser.add_argument('--headless', action='store_true', help='Use an isolated virtual KWin display and D-Bus session')
    parser.add_argument('--size', default='1120x800', help='Native window size, WIDTHxHEIGHT (minimum 820x640)')
    args = parser.parse_args()
    if windows and (args.display or args.wayland or args.headless or args.debug):
        parser.error('--display, --wayland, --headless and --debug require Linux')
    if args.headless and args.debug:
        parser.error('--headless and --debug cannot be combined')
    default_binary = ROOT / ('target/release/vsm-egui.exe' if windows else 'target/debug/vsm-egui')
    binary = (args.binary or default_binary).resolve()
    if not binary.is_file():
        parser.error(f'Executable not found: {binary}. Build vsm-egui or specify --binary.')
    output = args.output.resolve()
    try:
        output.mkdir(parents=True, exist_ok=False)
    except FileExistsError:
        parser.error(f'Output already exists: {output}. Choose a new --output directory.')
    events = output / 'events.jsonl'
    synthetic_pose_events(events)
    (output / 'fixture.json').write_text(json.dumps({
        'fixture': True, 'fixture_events_path': str(events), 'seconds': 0,
        'follow_vrchat_mute': True, 'preroll_seconds': 0.25, 'output_root': str(output / 'takes'),
    }), encoding='utf-8')
    (output / 'video.json').write_text(json.dumps({
        'enabled': False, 'sender_name': '__vsm_test_pattern', 'fps': 30,
        'follow_spout_recording': False,
    }), encoding='utf-8')
    environment = dict(os.environ)
    environment['VSM_EGUI_VERIFY_SIZE'] = args.size
    if args.backend:
        environment['WGPU_BACKEND'] = args.backend
    if args.power:
        environment['WGPU_POWER_PREF'] = args.power
    if not windows:
        environment.setdefault('XDG_RUNTIME_DIR', '/run/user/' + str(os.getuid()))
        if args.wayland:
            environment['WAYLAND_DISPLAY'] = args.wayland
        else:
            environment.pop('WAYLAND_DISPLAY', None)
            environment['DISPLAY'] = args.display or ':1'
            if not environment.get('XAUTHORITY'):
                candidates = [p for p in Path(environment['XDG_RUNTIME_DIR']).glob('xauth_*')
                              if p.stat().st_uid == os.getuid()]
                if len(candidates) == 1:
                    environment['XAUTHORITY'] = str(candidates[0])
    command = [str(binary), '--settings', str(output / 'settings.json'),
               '--fixture-config', str(output / 'fixture.json'), '--verify-output', str(output)]
    launch_directory = ROOT
    if args.headless:
        runtime = output / 'runtime'
        runtime.mkdir(mode=0o700)
        environment['PIPEWIRE_RUNTIME_DIR'] = environment['XDG_RUNTIME_DIR']
        environment['XDG_RUNTIME_DIR'] = str(runtime)
        for key, folder in [('XDG_CONFIG_HOME', 'config'), ('XDG_DATA_HOME', 'data'), ('XDG_CACHE_HOME', 'cache')]:
            environment[key] = str(output / folder)
        environment.pop('WAYLAND_DISPLAY', None)
        environment.pop('DISPLAY', None)
        environment['QT_QPA_PLATFORM'] = 'offscreen'
        launcher = output / 'session.sh'
        launcher.write_text('#!/bin/sh\ncd ' + shlex.quote(str(ROOT)) + ' || exit 1\nexec '
                            + shlex.join(command) + '\n', encoding='utf-8')
        launcher.chmod(0o700)
        # KWin splits the session command on spaces, including spaces in absolute paths.
        launch_directory = output
        command = ['dbus-run-session', '--', 'kwin_wayland', '--virtual', '--no-lockscreen',
                   '--no-global-shortcuts', '--no-kactivities', '--width', '1280', '--height', '960',
                   '--socket', 'wayland-vsm', '--exit-with-session', './session.sh']
    if args.debug:
        command = ['gdb', '--batch', '--nx', '-ex', 'set disable-randomization off', '-ex', 'set pagination off',
                   '-ex', 'run', '-ex', 'thread apply all bt 12', '--args'] + command
    with (output / 'app.log').open('wb') as log:
        child = subprocess.Popen(command, cwd=launch_directory, env=environment, stdout=log, stderr=subprocess.STDOUT,
                                 start_new_session=not windows)
        timer = None
        try:
            if args.debug:
                def interrupt_owned_group():
                    if child.poll() is None:
                        os.killpg(child.pid, signal.SIGINT)
                timer = threading.Timer(15, interrupt_owned_group)
                timer.start()
            result = child.wait(timeout=160)
        except subprocess.TimeoutExpired:
            if windows:
                child.kill()
            else:
                os.killpg(child.pid, signal.SIGKILL)
            child.wait()
            raise SystemExit('Native window timed out before verification completed; see ' + str(output / 'app.log'))
        finally:
            if timer:
                timer.cancel()
    report = output / 'report.json'
    if not report.exists():
        raise SystemExit(f'Native UI verification exited with code {result} without report.json; see {output / "app.log"}')
    data = json.loads(report.read_text(encoding='utf-8'))
    if result or not data['success']:
        raise SystemExit(f'Native UI verification failed at stage {data["stage"]} (exit {result}): {data["error"]}; see {report}')
    print(json.dumps({key: data[key] for key in ['success', 'stage', 'seconds', 'screenshots']}, ensure_ascii=False))

if __name__ == '__main__':
    main()
