#!/usr/bin/env node
// Native GUI check with a virtual microphone; --real-vrchat captures real game audio.
// Requires a debug VSM build, Node's built-in WebSocket, pactl and pw-cat.
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { mkdir, open, readFile, writeFile, access, readdir } from 'node:fs/promises';
import { createServer } from 'node:net';
import { createSocket } from 'node:dgram';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { setTimeout as delay } from 'node:timers/promises';
import { WebKitInspector } from './lib/webkit-inspector.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { values } = parseArgs({ options: {
  output: { type: 'string', default: 'out/linux/gui-check' },
  sender: { type: 'string' },
  'real-vrchat': { type: 'boolean', default: false },
  'spout-follow': { type: 'boolean', default: false },
  'osc-query-port': { type: 'string' },
  'capture-only': { type: 'boolean', default: false },
  'expected-game-streams': { type: 'string' },
} });
if (values.sender) assert.match(values.sender, /^VRCSender\d+$/, 'The sender must use VRChat sender naming');
if (values['real-vrchat']) assert.ok(values.sender, '--real-vrchat requires --sender');
if (values['expected-game-streams'] !== undefined) assert.match(values['expected-game-streams'], /^\d+$/);
if (values['spout-follow']) {
  assert.ok(values['real-vrchat'], '--spout-follow requires --real-vrchat');
  assert.match(values['osc-query-port'] ?? '', /^\d+$/, '--spout-follow requires --osc-query-port');
  assert.ok(Number(values['osc-query-port']) > 0 && Number(values['osc-query-port']) < 65536);
}
const output = path.resolve(root, values.output);
await mkdir(output, { recursive: true });
const settings = path.join(output, 'settings.json');
assert.equal(await access(settings).then(() => true, () => false), false, 'Choose a new --output directory; test settings already exist');
const sink = `vsm_gui_verification_${process.pid}`;
const source = `${sink}_source`;
const modules = [], children = [], handles = [];
let inspector, camera, stage = 'setup';
const report = { mode: values['spout-follow'] ? 'real-vrchat-spout-follow' : values['capture-only'] ? 'capture-only' : values['real-vrchat'] ? 'real-vrchat' : values.sender ? 'spout2pw' : 'synthetic-video', sender: values.sender ?? null };

// Explicit real-camera check only. The port must identify VRChat's loopback
// OSCQuery server; restore its two original values after the test app exits.
async function cameraControl(port) {
  async function query(path) {
    const response = await fetch(`http://127.0.0.1:${port}/${path}`, { signal: AbortSignal.timeout(3000) });
    assert.ok(response.ok, `OSCQuery ${path}: ${response.status}`);
    return response.json();
  }
  const host = await query('?HOST_INFO');
  assert.match(host.NAME, /^VRChat-Client-/);
  assert.equal(host.OSC_TRANSPORT, 'UDP');
  assert.ok(['127.0.0.1', 'localhost'].includes(host.OSC_IP));
  assert.ok(Number.isInteger(host.OSC_PORT) && host.OSC_PORT > 0 && host.OSC_PORT < 65536);
  const mode = await query('usercamera/Mode'), streaming = await query('usercamera/Streaming');
  assert.ok((mode.ACCESS & 2) && (streaming.ACCESS & 2), 'Camera endpoints must be writable');
  assert.ok(Number.isInteger(mode.VALUE[0]));
  assert.equal(typeof streaming.VALUE[0], 'boolean');
  const original = { mode: mode.VALUE[0], streaming: streaming.VALUE[0] };
  async function send(address, value) {
    function string(text) { return Buffer.from(`${text}\0`.padEnd(Math.ceil((text.length + 1) / 4) * 4, '\0')); }
    const type = typeof value === 'boolean' ? (value ? 'T' : 'F') : 'i';
    const data = type === 'i' ? Buffer.alloc(4) : Buffer.alloc(0);
    if (type === 'i') data.writeInt32BE(value);
    const socket = createSocket('udp4');
    try {
      await new Promise((resolve, reject) => {
        socket.once('error', reject);
        socket.send(Buffer.concat([string(address), string(`,${type}`), data]), host.OSC_PORT, '127.0.0.1', error => error ? reject(error) : resolve());
      });
    } finally { socket.close(); }
    await waitFor(`camera ${address}=${value}`, async () => (await query(address.slice(1))).VALUE[0] === value);
  }
  return { original, send, async restore() {
    await send('/usercamera/Streaming', original.streaming);
    await send('/usercamera/Mode', original.mode);
  } };
}

function command(executable, args, options = {}) {
  return execFileSync(executable, args, { cwd: root, ...options });
}
function spawnChild(executable, args, options = {}) {
  const child = spawn(executable, args, { cwd: root, ...options });
  children.push(child);
  return child;
}
async function waitFor(name, check, milliseconds = 15000) {
  stage = name;
  const deadline = Date.now() + milliseconds;
  let last;
  while (Date.now() < deadline) {
    try { const value = await check(); if (value) return value; } catch (error) { last = error; }
    await delay(100);
  }
  throw new Error(`${name} timed out${last ? `: ${last.message}` : ''}`);
}
async function state() { return inspector.invoke('studio_status'); }
async function poll() { return inspector.evaluate('poll()'); }
async function click(id) {
  await waitFor(`${id} ready`, () => inspector.evaluate('!busy && !workspacePending && !inputPending && !videoConfigPending'));
  return inspector.click(id);
}
async function mutedPlayers() {
  await inspector.run(`for (const id of ['player','video-player','game-audio-player']) {
    const element = document.getElementById(id); element.muted = true; element.volume = 0;
  }`);
}
async function checkPlayback(button, element, snapshot) {
  await mutedPlayers();
  await inspector.click(button);
  const playing = await waitFor(`${element} playback`, async () => inspector.evaluate(`(() => {
    const p = document.getElementById(${JSON.stringify(element)});
    if (p.error) throw new Error(JSON.stringify({code:p.error.code,message:p.error.message,src:p.currentSrc,network:p.networkState,ready:p.readyState}));
    return !p.paused && p.currentTime > 0.1 && p.readyState >= 2 && {time:p.currentTime,duration:p.duration,src:p.currentSrc};
  })()`));
  const seek = await inspector.evaluate(`(() => { const p=document.getElementById(${JSON.stringify(element)});
    p.pause(); const target=p.duration*0.55; p.currentTime=target; return target; })()`);
  playing.seekTime = await waitFor(`${element} seek`, () => inspector.evaluate(`(() => {
    const p=document.getElementById(${JSON.stringify(element)});
    return !p.seeking && Math.abs(p.currentTime - ${seek}) < 0.1 && p.currentTime;
  })()`));
  await inspector.snapshot(path.join(output, snapshot));
  await inspector.run(`await document.getElementById(${JSON.stringify(element)}).play()`);
  await waitFor(`${element} playback after seek`, () => inspector.evaluate(`(() => {
    const p=document.getElementById(${JSON.stringify(element)});
    return (!p.paused || p.ended) && p.currentTime > ${seek + 0.04};
  })()`));
  await inspector.evaluate(`document.getElementById(${JSON.stringify(element)}).pause()`);
  return playing;
}
async function savedTake(previousCount) {
  await waitFor('recording finalized', async () => {
    const s = await state();
    if (s.engine.archive_error) throw new Error(s.engine.archive_error);
    if (s.video.status?.error) throw new Error(s.video.status.error);
    return !s.engine.recording && !s.engine.gain_locked && !s.video.status?.active && s.video.status?.state !== 'finalizing' && s.engine.archive_state === 'saved';
  });
  await poll();
  const rows = await inspector.invoke('recordings');
  assert.equal(rows.length, previousCount + 1);
  return rows.find(row => row.directory !== report.audio?.directory);
}
try {
  if (values.sender && !values['real-vrchat']) {
    const processes = await Promise.all((await readdir('/proc')).filter(name => /^\d+$/.test(name)).map(pid =>
      readFile(`/proc/${pid}/comm`, 'utf8').then(s => s.trim(), () => '')));
    assert.ok(!processes.includes('VRChat.exe') && !processes.includes('vsm'), 'Close VRChat and VSM before creating the SDK game-audio fixture');
  }
  if (values['spout-follow']) {
    const running = await Promise.all((await readdir('/proc')).filter(name => /^\d+$/.test(name)).map(async pid =>
      (await readFile(`/proc/${pid}/comm`, 'utf8').catch(() => '')).trim() === 'vsm' ? pid : null));
    assert.deepEqual(running.filter(Boolean), [], 'Close other VSM instances before toggling the real camera');
    camera = await cameraControl(values['osc-query-port']);
    report.cameraBefore = camera.original;
    await camera.send('/usercamera/Mode', 2);
    await camera.send('/usercamera/Streaming', true);
  }
  modules.push(command('pactl', ['load-module', 'module-null-sink', `sink_name=${sink}`, 'sink_properties=device.description=VSM-GUI-Verification'], { encoding: 'utf8' }).trim());
  modules.push(command('pactl', ['load-module', 'module-remap-source', `master=${sink}.monitor`, `source_name=${source}`], { encoding: 'utf8' }).trim());
  const second = Buffer.alloc(48000 * 8);
  for (let n = 0; n < 48000; n++) {
    const sample = Math.sin(2 * Math.PI * 440 * n / 48000) * 0.1;
    second.writeFloatLE(sample, n * 8); second.writeFloatLE(sample, n * 8 + 4);
  }
  const tone = path.join(output, 'test-tone.f32');
  await writeFile(tone, Buffer.concat(Array(60).fill(second)));
  const audioProperties = values.sender && !values['real-vrchat']
    ? '{ application.name = "VRChat" application.process.binary = "VRChat.exe" node.name = "vsm.gui.verification.game" }'
    : '{ application.name = "VSM Test Microphone" node.name = "vsm.gui.verification.microphone" }';
  spawnChild('pw-cat', ['--playback', '--target', sink, '--format', 'f32', '--rate', '48000', '--channels', '2', '--raw',
    '--properties', audioProperties, tone], { stdio: 'ignore' });
  await writeFile(path.join(output, 'video.json'), JSON.stringify({ enabled: false, sender_name: values.sender ? '' : '__vsm_test_pattern', fps: 30 }));
  await delay(500);
  const server = createServer();
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const port = server.address().port;
  await new Promise(resolve => server.close(resolve));
  const log = await open(path.join(output, 'startup.log'), 'w'); handles.push(log);
  const app = spawnChild(path.join(root, 'target/debug/vsm'), ['--settings', settings], {
    env: { ...process.env, WEBKIT_INSPECTOR_HTTP_SERVER: `127.0.0.1:${port}`, PULSE_SINK: sink,
      XDG_CACHE_HOME: path.join(output, 'cache'), XDG_DATA_HOME: path.join(output, 'data'),
      XDG_CONFIG_HOME: path.join(output, 'config'), GSETTINGS_BACKEND: 'memory' },
    stdio: ['ignore', log.fd, log.fd],
  });
  await waitFor('VSM inspector startup', async () => {
    assert.equal(app.exitCode, null, 'VSM exited');
    const response = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(1000) });
    return (await response.text()).includes('Virtual Spatial Mic');
  });
  inspector = await WebKitInspector.connect(port);
  await waitFor('initial UI', () => inspector.evaluate('!!state && !!config && !document.getElementById("input-toggle").disabled'));
  report.freshProfile = await state();
  const recordingRoot = report.freshProfile.config.output_root;
  assert.ok(recordingRoot.startsWith(path.join(output, 'data') + path.sep), 'Missing XDG Documents must fall back to local app data');
  assert.equal(path.basename(recordingRoot), 'Recordings');
  const configuration = { input_mode: 'manual', endpoint_id: source, output_root: recordingRoot,
    channel: 0, gain_db: -18, save_raw: true, follow_vrchat_mute: false, source_mode: 'auto', monitor_endpoint: sink };
  await inspector.run(`config = await invoke('configure', {value:${JSON.stringify(configuration)}}); applyConfig(config); await poll();`);
  const selectedSource = await inspector.evaluate('document.getElementById("microphone").value');
  assert.equal(selectedSource, source, 'GUI did not enumerate/select the dedicated PipeWire source');
  await click('tab-audio');
  report.initial = await state();
  await inspector.snapshot(path.join(output, 'initial.png'));

  await click('input-toggle');
  report.input = await waitFor('native audio input', async () => {
    const s = await state(); return s.engine.active && s.engine.state === 'running' && s.engine.statistics?.output_frames > 0 && s;
  });
  await poll();
  await click('monitor-toggle');
  await waitFor('monitor output', async () => { const s = await state(); return s.monitor.ready && s.monitor.delivered_frames > 0; });
  if (!camera) {
    await click('record-toggle');
    await waitFor('audio recording start', async () => (await state()).engine.recording);
    await delay(1600);
    await inspector.snapshot(path.join(output, 'audio-recording.png'));
    await click('record-toggle');
    report.audio = await savedTake(0);
    assert.ok(report.audio.directory.startsWith(output + path.sep));
    const raw = command('ffmpeg', ['-v', 'error', '-i', path.join(report.audio.directory, 'raw/microphone.wav'), '-f', 'f32le', '-acodec', 'pcm_f32le', '-'], { maxBuffer: 32 * 1024 * 1024 });
    let peak = 0;
    for (let at = 0; at < raw.length; at += 4) peak = Math.max(peak, Math.abs(raw.readFloatLE(at)));
    assert.ok(peak > 0.05, `GUI recording lost the native test tone: ${peak}`);
    report.rawPeak = peak;
    if (!values['capture-only']) {
      await click('tab-library');
      await inspector.evaluate('refresh()');
      report.wavPlayback = await checkPlayback('play-original', 'player', 'wav-playback.png');
    }

    await click('tab-video');
    await waitFor('video connection', async () => { const s = await state(); return s.video.connection?.active && s; });
    if (values.sender) assert.equal((await state()).video.connection.sender_name, values.sender);
    await waitFor('canvas video preview', () => inspector.evaluate('!document.getElementById("video-preview").hidden'));
    await inspector.snapshot(path.join(output, 'video-preview.png'));
    await poll();
    await click('record-toggle');
    await waitFor('video recording start', async () => (await state()).video.status?.active);
    await delay(1600);
    await inspector.snapshot(path.join(output, 'video-recording.png'));
    await click('record-toggle');
    report.video = await savedTake(1);
    const recording = (await state()).video.status.report;
    report.videoEncoder = recording.encoder;
    report.gameAudioCapture = recording.game_audio_capture;
    if (values['expected-game-streams'] !== undefined) {
      assert.equal(recording.game_audio_capture.streams, Number(values['expected-game-streams']));
      assert.equal(recording.game_audio_capture.error, null);
      assert.equal(recording.warning, null);
    }
    if (['vaapi', 'nvenc'].includes(process.env.VSM_VIDEO_ENCODER)) {
      assert.equal(report.videoEncoder.name, `h264_${process.env.VSM_VIDEO_ENCODER} (hardware)`, 'Hardware encoding was required');
      assert.equal(report.videoEncoder.fallback_reason, null, 'Hardware encoding unexpectedly fell back');
    }
    assert.ok(report.video.video_path, 'Video file missing from the GUI library');
    report.videoMetadata = JSON.parse(command('ffprobe', ['-v', 'error', '-show_streams', '-show_format', '-of', 'json', report.video.video_path], { encoding: 'utf8' }));
    assert.equal(report.videoMetadata.streams.filter(s => s.codec_name === 'h264').length, 1);
    const audioTracks = report.videoMetadata.streams.filter(s => s.codec_name === 'aac');
    assert.equal(audioTracks.length, values.sender ? 3 : 1);
    if (values.sender) {
      assert.equal(audioTracks[0].tags.handler_name, 'VSM mix');
      assert.deepEqual(audioTracks.map(s => s.disposition.default), [1, 0, 0]);
    }
    command('ffmpeg', ['-v', 'error', '-i', report.video.video_path, '-map', '0', '-f', 'null', '-']);
    if (!values['capture-only']) {
      await click('tab-library');
      await inspector.evaluate('refresh()');
      await inspector.evaluate(`select(rows.find(r => r.directory === ${JSON.stringify(report.video.directory)}))`);
      report.videoPlayback = await checkPlayback('play-video', 'video-player', 'video-playback.png');
      if (values.sender) {
        report.gamePlayback = await waitFor('game audio playback', () => inspector.evaluate(`(() => {
          const p=document.getElementById('game-audio-player');
          if (p.error) throw new Error('Game audio decoder failed');
          return gameAudioReady && !document.getElementById('video-game-audio').disabled && p.readyState >= 2 && {time:p.currentTime,duration:p.duration};
        })()`));
      }
    }
  }
  if (camera) {
    await click('tab-video');
    await camera.send('/usercamera/Streaming', false);
    await waitFor('Spout output OFF before arming', async () => !(await state()).video.connection.active);
    await poll();
    await click('follow-spout-recording');
    await waitFor('Spout recording follow enabled', async () => (await state()).video.follow_spout_recording);
    report.spoutFollow = [];
    for (let take = 0; take < 2; take++) {
      const previous = new Set((await inspector.invoke('recordings')).map(row => row.directory));
      await camera.send('/usercamera/Streaming', true);
      await waitFor('Spout ON starts recording', async () => (await state()).video.status.active);
      const encoder = (await state()).video.status.encoder;
      if (['vaapi', 'nvenc'].includes(process.env.VSM_VIDEO_ENCODER)) {
        assert.equal(encoder.name, `h264_${process.env.VSM_VIDEO_ENCODER} (hardware)`);
        assert.equal(encoder.fallback_reason, null);
      }
      await delay(1800);
      await camera.send('/usercamera/Streaming', false);
      await savedTake(previous.size);
      const status = await state();
      const saved = status.video.status;
      assert.equal(saved.state, 'saved');
      assert.equal(saved.error, '', 'Spout OFF produced a recording warning');
      assert.equal(saved.report.warning, null);
      assert.equal(saved.report.stop_reason, 'spout_output_off');
      assert.equal(saved.report.audio_tracks, 3);
      assert.equal(status.video.spout_recording.state, 'waiting');
      assert.equal(status.video.spout_recording.error, '');
      assert.equal(status.engine.recording, false);
      assert.equal(status.engine.active, true);
      const row = (await inspector.invoke('recordings')).find(row => !previous.has(row.directory));
      assert.ok(row?.video_path, 'No new Spout-follow recording in the library');
      command('ffmpeg', ['-v', 'error', '-i', row.video_path, '-map', '0', '-f', 'null', '-']);
      report.spoutFollow.push({ directory: row.directory, encoder, report: saved.report });
    }
    await inspector.snapshot(path.join(output, 'spout-follow-stopped.png'));
  }
  await click('tab-audio');
  await poll();
  await click('input-toggle');
  await waitFor('input stopped', async () => !(await state()).engine.active);
  report.final = await state();
  assert.equal(report.final.monitor_enabled, false);
  report.consoleErrors = inspector.consoleErrors;
  assert.deepEqual(report.consoleErrors, [], 'WebView logged runtime errors');
  report.passed = true;
} catch (error) {
  report.passed = false; report.stage = stage; report.error = error.stack;
  if (inspector) {
    report.failureState = await state().catch(() => null);
    report.consoleErrors = inspector.consoleErrors;
    report.media = await inspector.evaluate(`Object.fromEntries(['player','video-player','game-audio-player'].map(id=>{
      const p=document.getElementById(id); return [id,{src:p.currentSrc,time:p.currentTime,duration:p.duration,paused:p.paused,seeking:p.seeking,ended:p.ended,ready:p.readyState,network:p.networkState,error:p.error&&{code:p.error.code,message:p.error.message}}];
    }))`).catch(() => null);
    report.mediaTransport = await inspector.run(`const player = document.getElementById('player');
      if (!player.currentSrc) return null;
      const response = await fetch(player.currentSrc, {headers:{Range:'bytes=0-127'}});
      return {origin:location.origin,status:response.status,headers:[...response.headers],bytes:[...new Uint8Array(await response.arrayBuffer())]};`).catch(error => ({error:error.message}));
    report.ui = await inspector.evaluate('document.body.innerText').catch(() => null);
    await inspector.snapshot(path.join(output, 'failure.png')).catch(() => {});
  }
  await writeFile(path.join(output, 'report.json'), JSON.stringify(report, null, 2));
  throw error;
} finally {
  try {
    if (inspector) {
      await inspector.invoke('record_control', { recording: false }).catch(() => {});
      await inspector.invoke('input_enable', { enabled: false }).catch(() => {});
      inspector.close();
    }
    for (const child of children.reverse()) {
      if (child.exitCode === null) {
        child.kill('SIGTERM');
        await Promise.race([new Promise(resolve => child.once('exit', resolve)), delay(3000)]);
        if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
      }
    }
    for (const handle of handles) await handle.close();
    for (const module of modules.reverse()) command('pactl', ['unload-module', module]);
  } finally {
    if (camera) {
      try { await camera.restore(); report.cameraRestored = true; }
      catch (error) {
        report.passed = false; report.cameraRestoreError = error.stack;
        await writeFile(path.join(output, 'report.json'), JSON.stringify(report, null, 2));
        throw error;
      }
    }
  }
}
await writeFile(path.join(output, 'report.json'), JSON.stringify(report, null, 2));
console.log(camera
  ? `PASS: real VRChat Spout ON/OFF recording twice, warning-free save, separate audio tracks and rearming; ${output}`
  : values['capture-only'] ? `PASS: native GUI WAV/MP4 capture, game-audio mixing, separate audio tracks and full-track decode; ${output}`
  : `PASS: native Linux GUI, PipeWire input/monitor, WAV/MP4 recording, preview and media playback; ${output}`);
