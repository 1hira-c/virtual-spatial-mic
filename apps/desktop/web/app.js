'use strict';
const { invoke, convertFileSrc } = window.__TAURI__.core;
// Linux playback URLs come from the scoped loopback media service. Other
// platforms continue to use Tauri's native asset protocol.
const mediaSource = source => /^http:\/\/127\.0\.0\.1:\d+\/vsm-media\//.test(source) ? source : convertFileSrc(source);
const el = id => document.getElementById(id);
const setText = (id, text) => {
  const node = el(id);
  if (!node) return;
  const label = node.querySelector('.label');
  if (label) label.textContent = text;
  else node.textContent = text;
};
let state, config, rows = [], selected, busy = false, lastArchive = '', wasRendering = false, monitorEnabled = false;
let pendingGain, gainTask, gainTimer, recordingPending = false, renaming;
let preferredOriginal = false, preferredVideo = false, playerKey = '', playerGeneration = 0, playerLoad = Promise.resolve();
let gameAudioGeneration = 0, gameAudioKey = '', gameAudioReady = false, gameAudioPlayPending, videoBuffering = true;
let videoConfigPending = false, previewRequest = false, previewGeneration = 0, lastVideoError = '', lastVideoState = '', wasVideoSaving = false;
let previewAbort, previewFrameNs = '', previewContext;
const previewUrl = convertFileSrc('frame', 'vsm-preview');
let workspace = 'audio', captureWorkspace = 'audio', workspaceInitialized = false, workspacePending = false, workspaceGeneration = 0;
const captureWorkspaces = ['audio', 'video'];
const workspaceNames = [...captureWorkspaces, 'library', 'settings'];
let settingsTask = Promise.resolve(), inputPending = false;
const AUTO_MICROPHONE = '__vsm_vrchat_auto';
let lastManualEndpointId = '', vrchatMicrophone;
const workspaceScroll = new Map();
function showWorkspace(name) {
  ++workspaceGeneration;
  if (name !== workspace) {
    workspaceScroll.set(workspace, window.scrollY || 0);
    if (workspace === 'library') {
      // Leaving the library pauses playback without losing the selected take or seek position.
      for (const id of ['player', 'video-player']) el(id).pause();
      releaseGameAudio();
    }
    clearVideoPreview();
  }
  workspace = name;
  for (const tab of workspaceNames) {
    const selected = tab === name;
    el(`tab-${tab}`).setAttribute('aria-selected', String(selected));
    el(`tab-${tab}`).tabIndex = selected ? 0 : -1;
    el(`${tab}-panel`).hidden = !selected;
  }
  if (captureWorkspaces.includes(name)) {
    const host = el(`${name}-panel`), live = el('live-panel');
    if (live.parentElement !== host) host.append(live);
    live.setAttribute('data-mode', name);
    setText('live-title', name === 'video' ? '動画収録' : '音声収録');
    el('audio-stage').hidden = name !== 'audio';
    el('video-settings').hidden = name !== 'video';
    const meters = el('capture-meters');
    const meterHost = el(name === 'video' ? 'control-meters-host' : 'audio-meters-host');
    if (meters.parentElement !== meterHost) meterHost.append(meters);
  }
  try { localStorage.setItem('vsm.workspace', name); } catch { /* Tabs work without storage. */ }
  window.scrollTo?.(0, workspaceScroll.get(name) || 0);
  updateWorkspace();
  if (name === 'library') ensureGameAudio();
}
function updateWorkspace() {
  const engine = state?.engine || {}, video = state?.video || {};
  const recording = !!engine.recording || !!video.status?.active;
  const saving = engine.archive_state === 'finalizing' || video.status?.state === 'finalizing' || (!recording && !recordingPending && !!engine.gain_locked);
  const locked = videoLocked() || workspacePending || videoConfigPending;
  for (const name of workspaceNames) {
    const tab = el(`tab-${name}`);
    tab.disabled = !workspaceInitialized || (captureWorkspaces.includes(name) && (workspacePending || (name !== captureWorkspace && locked)));
    tab.toggleAttribute('data-recording', name === captureWorkspace && recording);
    tab.title = tab.disabled && workspaceInitialized ? '収録・保存が終わると切り替えられます' : '';
  }
  el('capture-strip').hidden = workspace !== 'settings' && (workspace !== 'library' || !(engine.active || recording || saving || recordingPending));
  const obsLinked = state?.obs_link?.status?.state === 'connected' && !video.status?.active;
  setText('capture-summary', saving ? '保存中…' : recording ? (video.status?.active ? '録画中' : obsLinked ? '録音中 · OBSに連動' : '録音中') : recordingPending ? '収録を開始中…' : engine.active ? '入力待機中' : '入力は無効です');
  el('capture-strip').classList.toggle('recording', recording);
  el('capture-stop').hidden = !recording;
  el('capture-stop').disabled = busy || recordingPending || saving || obsLinked;
  setText('capture-stop', video.status?.active ? '録画を停止' : '録音を停止');
}
async function switchWorkspace(name) {
  if (!workspaceNames.includes(name) || !workspaceInitialized || name === workspace) return;
  if (!captureWorkspaces.includes(name) || name === captureWorkspace) { showWorkspace(name); return; }
  if (busy || videoLocked() || videoConfigPending) return;
  busy = true;
  workspacePending = true;
  const generation = workspaceGeneration;
  videoConfigPending = true;
  notice('');
  clearVideoPreview();
  el('record-toggle').disabled = true;
  updateWorkspace();
  try {
    await invoke('video_configure', { value: videoSettingsValue(name === 'video') });
    captureWorkspace = name;
    if (generation === workspaceGeneration) showWorkspace(name);
    await poll();
  } catch (error) {
    // The previous tab stays selected when a mode change is rejected.
    try { await poll(); } catch { /* Retain the original configuration error. */ }
    notice(error);
  } finally {
    busy = false;
    workspacePending = false;
    videoConfigPending = false;
    updateVideoState();
    updateWorkspace();
  }
}
// A separate small IPC snapshot keeps the meters responsive without refreshing
// diagnostics or the recording library at audio-meter cadence.
const levelViews = ['input', 'left', 'right'].map(name => {
  const root = el(`level-${name}`);
  return { root, track: root.querySelector('.level-track'), fill: root.querySelector('.level-fill'),
    hold: root.querySelector('.level-hold'), number: root.querySelector('.level-number'),
    clip: root.querySelector('.level-clip'), db: -60, peak: -60, holdUntil: 0, clipUntil: 0 };
});
let levelRequest = false, levelReceived = 0, levelTick = performance.now(), levelWasHidden = false;
function drawLevels(peaks, active) {
  const now = performance.now(), dt = Math.min((now - levelTick) / 1000, 1);
  levelTick = now;
  levelViews.forEach((v, i) => {
    const amplitude = active && Number.isFinite(peaks[i]) ? Math.max(0, peaks[i]) : 0;
    const db = amplitude > 0 ? 20 * Math.log10(amplitude) : -Infinity;
    v.db = active ? Math.max(-60, db, v.db - 30 * dt) : -60;
    if (!active) { v.peak = -60; v.holdUntil = 0; v.clipUntil = 0; }
    else if (db >= v.peak) { v.peak = Math.max(-60, db); v.holdUntil = now + 1000; }
    else if (now > v.holdUntil) v.peak = Math.max(v.db, v.peak - 30 * dt);
    if (amplitude >= 1) v.clipUntil = now + 2000;
    const clipped = now < v.clipUntil;
    v.fill.style.transform = `scaleX(${Math.min(1, (v.db + 60) / 60)})`;
    v.hold.style.left = `${Math.min(100, Math.max(0, (v.peak + 60) / 60 * 100))}%`;
    v.hold.hidden = v.peak <= -60;
    v.root.classList.toggle('near-clip', v.db >= -6);
    v.root.classList.toggle('clipped', clipped);
    v.clip.hidden = !clipped;
    // The numeric readout holds the sample peak for one second, like the marker.
    const text = v.peak <= -60 ? (active ? '≤−60' : '−∞') : v.peak.toFixed(1);
    v.number.firstChild.textContent = `${text} `;
    v.track.setAttribute('aria-valuenow', Math.min(0, v.db).toFixed(1));
    v.track.setAttribute('aria-valuetext', clipped ? `${text} dBFS、クリップ検出` : `${text} dBFS`);
  });
}
async function pollLevels() {
  if (document.hidden) { levelWasHidden = true; drawLevels([], false); return; }
  if (levelReceived && performance.now() - levelReceived > 500) drawLevels([], false);
  if (levelRequest) return;
  levelRequest = true;
  try {
    const levels = await invoke('audio_levels');
    levelReceived = performance.now();
    // Discard peaks accumulated while minimized instead of replaying old clips.
    drawLevels(levelWasHidden ? [] : levels.peaks, levels.active && !levelWasHidden);
    levelWasHidden = false;
  } catch { drawLevels([], false); }
  finally { levelRequest = false; }
}
setInterval(pollLevels, 50);
function notice(error) {
  el('notice').textContent = String(error);
  el('notice').hidden = !error;
  if (error && (!state || !window.__TAURI__)) {
    el('runtime').hidden = false;
    el('runtime').className = 'status-pill error';
    setText('runtime', 'バックエンド未接続');
  }
}
function action(id, fn, refreshState = true) { el(id).addEventListener('click', async () => { if (busy) return; busy = true; notice(''); try { await fn(); if (refreshState) await poll(); } catch (e) { notice(e); } finally { busy = false; } }); }
function updateSaveSummary() {
  const root = el('output-root').textContent;
  const name = root.split(/[\\/]/).filter(Boolean).pop() || '未設定';
  const raw = el('save-raw').checked ? '生データあり' : '生データなし';
  el('save-summary').textContent = `${name} · ${raw}`;
  el('save-summary').title = `${root} · ${raw}`;
}
function microphoneMode(value) {
  return value?.input_mode === 'vrchat' || value?.input_mode === 'manual' ? value.input_mode : value?.endpoint_id ? 'manual' : 'vrchat';
}
function updateCaptureDeviceSummary() {
  const microphone = el('microphone'), automatic = microphone.value === AUTO_MICROPHONE;
  const option = [...microphone.options].find(value => value.value === microphone.value);
  const device = state?.engine?.active ? state.engine.input_device : automatic ? vrchatMicrophone : undefined;
  const resolved = device?.name || (device?.endpoint_id ? [...microphone.options].find(value => value.value === device.endpoint_id)?.textContent : '');
  const name = resolved ? (automatic ? `自動：${resolved}` : resolved) : automatic ? '自動（VRChatのマイクを確認待ち）' : option?.textContent || 'マイクを選んでください';
  el('capture-device-summary').textContent = `${name} · ch ${Number(el('channel').value) + 1}`;
  el('capture-device-summary').title = automatic && !resolved ? `${vrchatMicrophone?.error || 'VRChatのマイクを確認しています。'}
確認できない場合は、マイクを手動で選んでください。` : name;
}
function settingsValue() {
  const microphone = el('microphone').value, automatic = microphone === AUTO_MICROPHONE;
  return { ...config, input_mode: automatic ? 'vrchat' : 'manual', endpoint_id: automatic ? lastManualEndpointId : microphone || lastManualEndpointId, channel: Number(el('channel').value), gain_db: Number(el('gain').value), save_raw: el('save-raw').checked, follow_vrchat_mute: el('follow-vrchat-mute').checked, monitor_endpoint: el('monitor-device').value };
}
function updateDeviceAvailability() {
  const locked = !config || inputPending || !!state?.engine?.active;
  for (const id of ['microphone', 'channel', 'save-raw', 'follow-vrchat-mute', 'choose-root']) el(id).disabled = locked;
  el('input-toggle').disabled = !config || inputPending;
  el('monitor-device').disabled = inputPending;
  el('gain').disabled = inputPending || !!state?.engine?.recording || !!state?.video?.status?.active || !!state?.engine?.gain_locked || recordingPending;
  updateSpoutRecordingControl();
}
function persistDeviceSettings() {
  updateCaptureDeviceSummary();
  updateSaveSummary();
  if (!config || inputPending || state?.engine?.active) return;
  // Serialize changes and leave the controls intact when an earlier save completes.
  settingsTask = settingsTask.then(async () => {
    if (inputPending || state?.engine?.active) return;
    await flushGain();
    config = await invoke('configure', { value: settingsValue() });
  }).catch(notice);
}
function applyObsSettings(o) { el('obs-enabled').checked = !!o.enabled; el('obs-host').value = o.host; el('obs-port').value = o.port; el('obs-password').value = ''; el('obs-password').placeholder = o.password_set ? '変更しない場合は空欄' : '未設定'; }
const obsLabels = { off: '無効', connecting: '接続中…', connected: '接続済み', auth_failed: 'パスワードが違います', disconnected: '未接続', stopped: '停止' };
function obsText(o) {
  const s = o.status || {};
  let text = obsLabels[s.state] || s.state || '';
  if (s.state === 'connected') text += o.obs_recording ? ' · OBS録画中' : ' · OBS録画待ち';
  if (s.error && s.state !== 'auth_failed') text += `：${s.error}`;
  return text;
}
function videoLocked() {
  const engine = state?.engine || {}, video = state?.video?.status || {};
  return !!engine.recording || !!video.active || !!engine.gain_locked || recordingPending || engine.archive_state === 'finalizing' || video.state === 'finalizing';
}
function videoSettingsValue(enabled = !!state?.video?.enabled) {
  return { enabled, sender_name: state?.video?.sender_name || '', fps: 30, audio_offset_ms: state?.video?.audio_offset_ms ?? 0, follow_spout_recording: !!state?.video?.follow_spout_recording };
}
async function saveVideoAudioOffset() {
  if (busy || videoLocked() || videoConfigPending || inputPending) return;
  const input = el('video-audio-offset-ms');
  const value = input.value.trim(), offset = Number(value);
  if (!value || !Number.isInteger(offset) || offset < -2000 || offset > 2000) {
    notice('動画の音声タイミングは−2000〜2000 msの整数で入力してください。');
    return;
  }
  busy = true;
  videoConfigPending = true;
  notice('');
  el('record-toggle').disabled = true;
  updateVideoState();
  updateWorkspace();
  try {
    const configured = await invoke('video_configure', { value: { ...videoSettingsValue(), audio_offset_ms: offset } });
    state.video.audio_offset_ms = configured.audio_offset_ms ?? offset;
    input.value = String(state.video.audio_offset_ms);
    await poll();
  } catch (error) {
    // Keep a rejected value available to correct; persisted settings stay unchanged.
    notice(error);
  } finally {
    busy = false;
    videoConfigPending = false;
    updateVideoState();
    updateWorkspace();
  }
}
function updateSpoutRecordingControl() {
  const video = state?.video || {}, input = el('follow-spout-recording');
  el('follow-spout-control').hidden = !video.enabled;
  if (!videoConfigPending) input.checked = !!video.follow_spout_recording;
  input.disabled = videoLocked() || videoConfigPending || inputPending || !!state?.obs_link?.enabled;
  input.title = state?.obs_link?.enabled ? '単体録画はOBS連携をOFFにしてください' : '入力が有効でSpout出力がONなら、すぐに録画を開始します';
}
async function saveSpoutRecordingSetting() {
  if (busy || videoLocked() || videoConfigPending || inputPending || state?.obs_link?.enabled || !state?.video?.enabled) {
    updateSpoutRecordingControl();
    return;
  }
  const enabled = el('follow-spout-recording').checked;
  busy = true;
  videoConfigPending = true;
  notice('');
  el('record-toggle').disabled = true;
  updateSpoutRecordingControl();
  updateWorkspace();
  try {
    const configured = await invoke('video_configure', { value: { ...videoSettingsValue(), follow_spout_recording: enabled } });
    state.video.follow_spout_recording = configured.follow_spout_recording ?? enabled;
    await poll();
  } catch (error) {
    notice(error);
  } finally {
    busy = false;
    videoConfigPending = false;
    updateVideoState();
    updateWorkspace();
  }
}
const spoutRecordingLabels = {
  input_waiting: '入力を有効にするとSpoutに連動します',
  obs_blocked: 'OBS連携をOFFにしてください',
  waiting: 'Spoutの出力を待っています',
  paused: 'SpoutをOFF→ONにすると録画を再開します',
  recording: '録画中 · Spoutに連動',
  failed: 'Spout連動の録画に失敗しました',
};
function videoConnected(video = state?.video || {}) {
  return !!video.status?.active || video.connection?.state === 'connected';
}
function updateVideoState() {
  const video = state?.video || {}, status = video.status || {}, connection = video.connection || {};
  updateSpoutRecordingControl();
  if (!videoConfigPending) el('video-enabled').checked = !!video.enabled;
  el('video-options').hidden = !el('video-enabled').checked;
  el('video-enabled').disabled = videoLocked() || videoConfigPending;
  const timing = el('video-audio-offset-ms');
  timing.disabled = videoLocked() || videoConfigPending || inputPending;
  if (!videoConfigPending && document.activeElement !== timing) timing.value = String(video.audio_offset_ms ?? 0);
  const connected = videoConnected(video);
  const size = connection.width && connection.height ? ` · ${connection.width}×${connection.height}` : '';
  const saveError = status.state === 'waiting' ? '' : status.error;
  const waitingLabel = { bridge_missing: 'Spout2PWの準備が必要です', vrchat_not_running: 'VRChatの起動待ち', error: '映像接続エラー' }[connection.state] || (connection.state === 'connecting' ? '接続中…' : '探しています…');
  let text = !video.enabled ? '待機中' : connected ? `接続済み${size}` : waitingLabel;
  let errorMessage = '';
  if (status.state === 'finalizing') text = '保存中…';
  else if (status.active) text = `録画中${size}`;
  if (saveError) {
    text = status.state === 'saved' ? `保存済み · 映像の警告：${saveError}` : `動画保存に失敗：${saveError}`;
    errorMessage = status.state === 'saved' ? `動画は保存しましたが、映像取得に問題がありました：${saveError}` : `動画保存に失敗しました：${saveError}`;
  }
  if (video.spout_recording?.state === 'failed' && video.spout_recording.error) {
    errorMessage = `Spout連動の録画に失敗しました：${video.spout_recording.error}`;
  }
  el('video-state').textContent = text;
  el('video-state').title = connection.error || '';
  el('video-preview-hint').textContent = connected ? '映像を待っています…' : connection.hint || connection.error || 'VRChatでカメラを開き、Spout出力をONにしてください';
  if (!connected) clearVideoPreview();
  const errorKey = errorMessage ? `${status.state}:${errorMessage}` : '';
  if (errorKey && errorKey !== lastVideoError) notice(errorMessage);
  lastVideoError = errorKey;
}
function clearVideoPreview() {
  ++previewGeneration;
  previewAbort?.abort();
  previewFrameNs = '';
  el('video-preview').hidden = true;
  el('video-preview-hint').hidden = false;
}
async function pollVideoPreview() {
  if (document.hidden || workspace !== 'video' || !state?.video?.enabled || videoConfigPending || !videoConnected()) {
    if (previewAbort || !el('video-preview').hidden) clearVideoPreview();
    return;
  }
  if (previewRequest) return;
  previewRequest = true;
  const generation = previewGeneration, controller = new AbortController();
  previewAbort = controller;
  let bitmap;
  try {
    // One frame in flight: late frames never accumulate behind the live image.
    const response = await fetch(`${previewUrl}?after=${encodeURIComponent(previewFrameNs)}`, { signal: controller.signal, cache: 'no-store' });
    if (generation !== previewGeneration || response.status === 204) return;
    if (!response.ok) return;
    bitmap = await createImageBitmap(await response.blob());
    if (generation !== previewGeneration || document.hidden || workspace !== 'video') return;
    const canvas = el('video-preview');
    if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
      canvas.width = bitmap.width;
      canvas.height = bitmap.height;
    }
    previewContext ||= canvas.getContext('2d', { alpha: false, desynchronized: true });
    previewContext.drawImage(bitmap, 0, 0);
    previewFrameNs = response.headers.get('X-VSM-Frame-Ns') || '';
    canvas.hidden = false;
    el('video-preview-hint').hidden = true;
  } catch { /* Connection/recording status reports failures without interrupting audio. */ }
  finally {
    bitmap?.close();
    if (previewAbort === controller) previewAbort = undefined;
    previewRequest = false;
  }
}
setInterval(pollVideoPreview, 1000 / 30);
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    clearVideoPreview();
    if (!el('video-audio-controls').hidden) el('video-player').pause();
    releaseGameAudio();
  } else if (workspace === 'library') ensureGameAudio();
});
function applyConfig(c) {
  config = c;
  lastManualEndpointId = c.endpoint_id || '';
  const microphone = el('microphone');
  if (microphoneMode(c) === 'manual' && lastManualEndpointId && ![...microphone.options].some(value => value.value === lastManualEndpointId)) {
    const missing = document.createElement('option');
    missing.value = lastManualEndpointId;
    missing.textContent = '保存したマイク（見つかりません）';
    missing.disabled = true;
    microphone.append(missing);
  }
  microphone.value = microphoneMode(c) === 'vrchat' ? AUTO_MICROPHONE : lastManualEndpointId;
  el('channel').value = c.channel; el('gain').value = c.gain_db; el('gain-value').value = `${c.gain_db} dB`; el('save-raw').checked = c.save_raw; el('follow-vrchat-mute').checked = c.follow_vrchat_mute !== false; el('output-root').textContent = c.output_root; el('output-root').title = c.output_root; el('monitor-device').value = c.monitor_endpoint;
  updateCaptureDeviceSummary();
  updateDeviceAvailability();
}
function flushGain() {
  clearTimeout(gainTimer);
  gainTimer = undefined;
  if (gainTask) return gainTask;
  gainTask = (async () => {
    while (pendingGain !== undefined) {
      const db = pendingGain;
      pendingGain = undefined;
      const applied = await invoke('configure_gain', { gainDb: db });
      config.gain_db = applied;
    }
  })().catch(async error => {
    pendingGain = undefined;
    // Reconcile the control with the engine after a rejected or failed request.
    const latest = await invoke('studio_status');
    config.gain_db = latest.config.gain_db;
    el('gain').value = config.gain_db;
    el('gain-value').value = `${config.gain_db} dB`;
    throw error;
  }).finally(() => { gainTask = undefined; });
  return gainTask;
}
async function save() { await settingsTask; applyConfig(await invoke('configure', { value: settingsValue() })); }
function select(row) {
  if (renaming && recordingKey(renaming) !== recordingKey(row.directory)) closeRename();
  if (recordingKey(selected?.directory) !== recordingKey(row.directory)) preferredVideo = !!row.video_path;
  selected = row;
  el('selected-name').textContent = row.name || '録音';
  el('selected-info').textContent = row.message || '';
  el('play-video').hidden = !row.video_path;
  el('play-video').disabled = !row.video_path;
  el('play-processed').disabled = !row.audio_path;
  el('play-original').disabled = !row.raw_saved;
  el('reveal').disabled = false;
  el('render').disabled = !row.can_reprocess || !!state?.render.active;
  el('render-gain').value = row.config?.gain_db ?? -18;
  el('rename').disabled = !canRename();
  renderList();
  syncPlayer().catch(notice);
}
function renderList() {
  const box = el('recordings');
  box.replaceChildren();
  if (!rows.length) {
    const p = document.createElement('p');
    p.className = 'empty';
    p.textContent = '保存した録音がここに並びます。';
    box.append(p);
    return;
  }
  for (const row of rows) {
    const button = document.createElement('button');
    button.className = 'take';
    button.setAttribute('role', 'option');
    button.setAttribute('aria-selected', String(row.directory === selected?.directory));
    const rowTop = document.createElement('div');
      rowTop.className = 'take-heading';
      const title = document.createElement('strong');
      title.textContent = row.name;
      title.title = row.name;
    const badge = document.createElement('span');
    badge.className = 'version-chip';
    badge.textContent = row.video_path ? '動画' : row.can_reprocess ? 'RAW+VSM' : 'VSM';
    rowTop.append(title, badge);
    const info = document.createElement('small');
    info.textContent = row.can_reprocess ? '原音データあり · 再処理可能' : (row.message || 'バイノーラル処理済み');
    button.append(rowTop, info);
    button.addEventListener('click', () => select(row));
    box.append(button);
  }
}
// The folder picker and a just-created take can use ordinary Windows paths,
// while canonical paths returned after finalization include the verbatim prefix.
function recordingKey(path) { return (path || '').replace(/^\\\\\?\\/, '').replaceAll('\\', '/'); }
let refreshGeneration = 0;
async function refresh() {
  const generation = ++refreshGeneration;
  const updated = await invoke('recordings');
  if (generation !== refreshGeneration) return;
  const path = recordingKey(selected?.directory);
  const unique = new Map(updated.map(row => [recordingKey(row.directory), row]));
  if (selected && !unique.has(path)) unique.set(path, selected);
  rows = [...unique.values()];
  const row = unique.get(path) || rows[0];
  if (row) select(row); else { clearPlayer(); renderList(); }
}
let gameAudioStatus = '';
function setGameAudioStatus(text) {
  // A playback failure stays visible until a retry succeeds or the take changes.
  gameAudioStatus = text;
  const shown = videoAudioError || text;
  el('game-audio-state').textContent = shown;
  el('game-audio-state').hidden = !shown;
}
function releaseGameAudio() {
  ++gameAudioGeneration;
  gameAudioKey = '';
  gameAudioReady = false;
  gameAudioPlayPending = undefined;
  const game = el('game-audio-player');
  game.pause();
  game.removeAttribute('src');
  game.load();
}
function gameAudioVisible() {
  return workspace === 'library' && !document.hidden && !el('video-player').hidden && !el('video-audio-controls').hidden;
}
// The microphone checkbox needs the video routed through a Web Audio gain.
// An element can be captured only once, so a created context/source is kept for
// retry and never left half-routed. Failures pause rather than play a selection
// different from the checkboxes; the next play retries.
let videoAudioContext, videoMicSource, videoMicGain, videoAudioError = '';
function ensureVideoAudio() {
  if (videoMicGain) return;
  const AudioContextType = window.AudioContext || window.webkitAudioContext;
  if (!AudioContextType) throw new Error('このWebViewはWeb Audioに対応していません');
  if (!videoAudioContext) {
    videoAudioContext = new AudioContextType();
    videoAudioContext.onstatechange = () => {
      if (videoAudioContext.state !== 'running' && !el('video-player').paused && videoAudioRequired()) {
        failVideoAudio(new Error(`音声出力が停止しました（${videoAudioContext.state}）`));
      }
    };
  }
  videoMicSource ||= videoAudioContext.createMediaElementSource(el('video-player'));
  const gain = videoAudioContext.createGain();
  gain.connect(videoAudioContext.destination);
  videoMicSource.connect(gain);
  videoMicGain = gain;
}
function videoAudioRequired() {
  // A captured video is audible only through the complete, running graph.
  return !!videoMicSource || (!el('video-player').hidden && !el('video-audio-controls').hidden);
}
function videoAudioBlocked() {
  return videoAudioRequired() && !(videoMicGain && videoAudioContext.state === 'running');
}
function setVideoAudioError(text) {
  videoAudioError = text;
  setGameAudioStatus(gameAudioStatus);
}
function failVideoAudio(error) {
  el('video-player').pause();
  el('game-audio-player').pause();
  const message = `マイクとVRChat音声を再生できません。もう一度再生すると再試行します：${error?.message || error}`;
  setVideoAudioError(message);
  notice(message);
}
function prepareVideoAudio() {
  if (!videoAudioRequired()) return;
  try {
    ensureVideoAudio();
  } catch (error) {
    failVideoAudio(error);
    return;
  }
  syncVideoAudio();
  const context = videoAudioContext, generation = playerGeneration;
  if (context.state === 'running') {
    setVideoAudioError('');
    return;
  }
  let resumed;
  try { resumed = Promise.resolve(context.resume()); } catch (error) { resumed = Promise.reject(error); }
  resumed.then(() => {
    if (context.state !== 'running') throw new Error(`音声出力を開始できません（${context.state}）`);
    if (generation !== playerGeneration) return;
    setVideoAudioError('');
    syncGameAudio(true);
  }).catch(error => { if (generation === playerGeneration) failVideoAudio(error); });
}
function syncVideoAudio() {
  // Native controls own the overall mute/volume; the checkboxes only select sources.
  const video = el('video-player'), game = el('game-audio-player');
  const masterMuted = video.muted || video.volume === 0;
  if (videoMicGain) videoMicGain.gain.value = el('video-mic-audio').checked && !masterMuted ? 1 : 0;
  game.volume = video.volume;
  game.muted = masterMuted || !el('video-game-audio').checked || el('video-game-audio').disabled;
}
function failGameAudio(error) {
  gameAudioReady = false;
  el('game-audio-player').pause();
  el('video-game-audio').disabled = true;
  syncVideoAudio();
  setGameAudioStatus('VRChat音声を再生できません');
  notice(`VRChat音声を再生できません：${error}`);
}
function syncGameAudio(force = false) {
  syncVideoAudio();
  const video = el('video-player'), game = el('game-audio-player');
  if (!gameAudioReady || !gameAudioVisible()) { game.pause(); return; }
  game.playbackRate = video.playbackRate;
  if (force || Math.abs(game.currentTime - video.currentTime) > 0.12) {
    try { game.currentTime = video.currentTime; } catch { /* Retry when the media can seek. */ }
  }
  // VRChat audio never plays alone while the microphone route is unavailable.
  if (video.paused || video.ended || videoBuffering || video.seeking || videoAudioBlocked() || (Number.isFinite(game.duration) && video.currentTime >= game.duration)) { game.pause(); return; }
  if (!game.paused || gameAudioPlayPending) return;
  const generation = gameAudioGeneration;
  try {
    const pending = game.play();
    gameAudioPlayPending = pending;
    Promise.resolve(pending).then(() => {
      if (generation === gameAudioGeneration && (!gameAudioVisible() || video.paused || videoBuffering)) game.pause();
    }).catch(error => {
      if (generation !== gameAudioGeneration) return;
      if (error?.name === 'AbortError' && (video.paused || videoBuffering || !gameAudioVisible())) return;
      failGameAudio(error);
    }).finally(() => { if (gameAudioPlayPending === pending) gameAudioPlayPending = undefined; });
  } catch (error) { if (generation === gameAudioGeneration) failGameAudio(error); }
}
async function ensureGameAudio() {
  const row = selected;
  if (!row?.has_game_audio || !gameAudioVisible() || !el('video-player').getAttribute('src')) return;
  const key = JSON.stringify([playerKey, recordingKey(row.directory)]);
  if (key === gameAudioKey) return;
  releaseGameAudio();
  gameAudioKey = key;
  const generation = gameAudioGeneration, mainGeneration = playerGeneration;
  el('video-game-audio').disabled = false;
  syncVideoAudio();
  setGameAudioStatus('VRChat音声を読み込み中…');
  try {
    const path = await invoke('recording_game_audio', { path: row.directory });
    if (generation !== gameAudioGeneration || mainGeneration !== playerGeneration || !gameAudioVisible()) return;
    const game = el('game-audio-player');
    game.src = mediaSource(path);
    game.load();
    syncVideoAudio();
    if (game.readyState >= 1) {
      gameAudioReady = true;
      setGameAudioStatus('');
      syncGameAudio(true);
    }
  } catch (error) { if (generation === gameAudioGeneration && mainGeneration === playerGeneration) failGameAudio(error); }
}
function clearPlayer() {
  ++playerGeneration;
  releaseGameAudio();
  videoBuffering = true;
  playerKey = '';
  playerLoad = Promise.resolve();
  for (const id of ['player', 'video-player']) {
    el(id).pause();
    el(id).removeAttribute('src');
    el(id).load();
  }
  el('player').hidden = false;
  el('video-player').hidden = true;
  el('video-player').muted = false;
  videoAudioError = '';
  el('video-audio-controls').hidden = true;
  el('video-mic-audio').checked = true;
  el('video-game-audio').checked = true;
  el('video-game-audio').disabled = false;
  syncVideoAudio();
  setGameAudioStatus('');
  el('playing').textContent = '';
  for (const id of ['play-video', 'play-processed', 'play-original']) {
    el(id).setAttribute('aria-pressed', 'false');
    el(id).classList.remove('btn-primary');
    el(id).classList.add('btn-secondary');
  }
}
async function syncPlayer(autoplay = false) {
  const row = selected;
  if (!row?.video_path && !row?.audio_path && !row?.raw_saved) {
    clearPlayer();
    el('playing').textContent = row ? '再生できるファイルがありません' : '';
    return;
  }
  const video = !!row.video_path && (preferredVideo || (!row.audio_path && !row.raw_saved));
  const original = !video && row.raw_saved && (preferredOriginal || !row.audio_path);
  const kind = video ? 'video' : original ? 'original' : 'processed';
  const player = el(video ? 'video-player' : 'player');
  const key = JSON.stringify([recordingKey(row.directory), kind, video ? row.video_path : original ? '' : row.audio_path, video && !!row.has_game_audio]);
  // Refreshing the list must not reset playback or its seek position.
  if (key !== playerKey) {
    clearPlayer();
    playerKey = key;
    const generation = playerGeneration;
    playerLoad = (async () => {
      try {
        const path = video
          ? await invoke('recording_video', { path: row.directory })
          : await invoke('recording_audio', { path: row.directory, original: !!original });
        // A slower previous selection must never replace the current recording.
        if (generation !== playerGeneration) return;
        player.src = mediaSource(path);
        player.load();
        el('player').hidden = video;
        el('video-player').hidden = !video;
        el('video-audio-controls').hidden = !(video && row.has_game_audio);
        if (video) syncVideoAudio();
        el('playing').textContent = video ? (row.has_game_audio ? '動画 · マイク / VRChat音声' : '動画 · 処理済み音声') : original ? '原音 (RAW)' : '処理済み音声';
        const id = video ? 'play-video' : original ? 'play-original' : 'play-processed';
        el(id).setAttribute('aria-pressed', 'true');
        el(id).classList.add('btn-primary');
        el(id).classList.remove('btn-secondary');
      } catch (error) {
        if (generation !== playerGeneration) return;
        clearPlayer();
        notice(error);
      }
    })();
  }
  const generation = playerGeneration;
  await playerLoad;
  if (video && generation === playerGeneration && playerKey === key) {
    syncVideoAudio();
    ensureGameAudio();
  }
  if (autoplay && workspace === 'library' && generation === playerGeneration && playerKey === key && player.getAttribute('src')) {
    try { await player.play(); }
    catch (error) {
      // A Web Audio failure pauses during play and has already reported its cause.
      if (generation === playerGeneration && !(error?.name === 'AbortError' && videoAudioError)) throw error;
    }
  }
}
async function play(original) { preferredVideo = false; preferredOriginal = original; await syncPlayer(true); }
async function playVideo() { preferredVideo = true; await syncPlayer(true); }
async function poll() {
  state = await invoke('studio_status');
  const e = state.engine, active = !!e.active, recording = !!e.recording || !!state.video?.status?.active;
  if (!workspaceInitialized) {
    captureWorkspace = state.video?.enabled ? 'video' : 'audio';
    workspaceInitialized = true;
    let saved;
    try { saved = localStorage.getItem('vsm.workspace'); } catch { /* Use the current capture mode. */ }
    showWorkspace(saved === 'library' || saved === 'settings' ? saved : captureWorkspace);
  } else if (!workspacePending) {
    captureWorkspace = state.video?.enabled ? 'video' : 'audio';
    if (captureWorkspaces.includes(workspace) && workspace !== captureWorkspace) showWorkspace(captureWorkspace);
  }
  if (recording || !active || e.archive_state === 'failed') recordingPending = false;
  monitorEnabled = state.monitor_enabled;
  if (state.fixture) {
    el('runtime').hidden = false;
    el('runtime').className = 'status-pill warning';
    setText('runtime', 'テストモード（合成音声）');
  } else {
    el('runtime').hidden = true;
  }
  const mute = e.vrchat_mute || {};
  const waitingMute = active && state.config.follow_vrchat_mute !== false && !mute.known;
  const muted = active && !!mute.enabled && !!mute.muted;
  const liveLabel = !active ? '待機中' : waitingMute ? 'ミュート状態待ち' : muted ? 'ミュート中' : (e.pose_ready ? '準備完了' : '位置データ待ち');
  setText('live-state', liveLabel);
  el('live-state').classList.toggle('running', active && e.pose_ready && !muted && !waitingMute);
  el('live-state').classList.toggle('waiting', active && (!e.pose_ready || muted || waitingMute));
  setText('input-toggle', active ? '入力を無効にする' : '入力を有効にする');
  el('input-toggle').classList.toggle('active', active);
  const obs = state.obs_link, obsLinked = obs.status?.state === 'connected';
  updateVideoState();
  const video = state.video || {}, finalizing = video.status?.state === 'finalizing' || e.archive_state === 'finalizing' || (!recording && !recordingPending && !!e.gain_locked);
  el('record-toggle').disabled = videoConfigPending || workspacePending || !active || (obsLinked && !video.status?.active) || recordingPending || finalizing || (!recording && !!e.gain_locked) || (!recording && video.enabled && !videoConnected(video));
  setText('record-toggle', video.enabled ? (recording ? '録画を停止' : '録画を開始') : (recording ? '録音を停止' : '録音を開始'));
  el('record-toggle').classList.toggle('recording', recording);
  const spoutText = video.enabled && video.follow_spout_recording ? spoutRecordingLabels[video.spout_recording?.state] || '' : '';
  el('record-state').textContent = finalizing ? '保存中…' : recording ? (video.status?.active ? (video.spout_recording?.state === 'recording' ? spoutRecordingLabels.recording : '録画中') : obsLinked ? '録音中 · OBSの録画に連動' : '録音中') : spoutText || (active ? (obsLinked ? 'OBSの録画開始を待っています · 直前の音声も保持しています' : '待機中 · 直前の音声も保持しています') : '');
  el('obs-state').textContent = obsText(obs);
  el('obs-summary').textContent = obs.enabled ? obsText(obs) : '無効';
  el('pose-state').textContent = waitingMute ? 'VRChatのミュート状態を確認しています。' : muted ? 'VRChatでミュート中です。' : e.message || '';
  updateDeviceAvailability();
  updateCaptureDeviceSummary();
  el('monitor-toggle').disabled = !active;
  setText('monitor-toggle', monitorEnabled ? 'モニター停止' : 'モニター開始');
  el('monitor-state').textContent = state.monitor.error || (state.monitor.ready ? '出力中' : monitorEnabled ? '準備中' : '');
  updateSaveSummary();
  el('connection').textContent = JSON.stringify({ osc: e.network || '未接続', camera: video.connection || {}, preview: video.preview_transport || {}, recording: video.status || {} }, null, 2);
  const r = state.render;
  el('cancel').hidden = !r.active;
  el('progress').hidden = !r.active;
  el('progress').value = Number(r.progress) || 0;
  el('render-state').textContent = r.cancelled ? 'キャンセルしました。前回の音声は残っています。' : r.error || r.message || '';
  el('render').disabled = !selected?.can_reprocess || !!r.active;
  el('rename').disabled = !canRename();
  if (e.archive_error) notice(`保存に失敗しました：${e.archive_error}`);
  else if (e.state === 'failed') notice(e.message);
  const archive = e.last_directory || '';
  const videoFinished = wasVideoSaving && !video.status?.active && !finalizing;
  const videoSaved = video.status?.state === 'saved' && lastVideoState !== 'saved';
  if ((wasRendering && !r.active) || archive !== lastArchive || videoFinished || videoSaved) {
    lastArchive = archive;
    await refresh();
  }
  wasRendering = !!r.active;
  wasVideoSaving = !!video.status?.active || finalizing;
  lastVideoState = video.status?.state || '';
  updateWorkspace();
}
function canRename() {
  return !!selected && ['stopped', 'complete', 'failed', 'cancelled'].includes(selected.status) && !state?.render.active && state?.video?.status?.state !== 'finalizing';
}
function closeRename() {
  renaming = undefined;
  el('rename-form').hidden = true;
  el('name-display').hidden = false;
  el('rename-error').hidden = true;
}
el('rename').addEventListener('click', () => {
  if (busy || !canRename()) return;
  renaming = selected.directory;
  el('rename-input').value = selected.name;
  el('rename-error').hidden = true;
  el('name-display').hidden = true;
  el('rename-form').hidden = false;
  el('rename-input').focus();
  el('rename-input').select();
});
el('rename-cancel').addEventListener('click', () => { if (!busy) { closeRename(); el('rename').focus(); } });
el('rename-input').addEventListener('keydown', event => {
  if (event.key === 'Escape' && !busy) { event.preventDefault(); closeRename(); el('rename').focus(); }
});
el('rename-form').addEventListener('submit', async event => {
  event.preventDefault();
  if (busy || !renaming) return;
  busy = true;
  el('rename-save').disabled = true;
  el('rename-cancel').disabled = true;
  el('rename-error').hidden = true;
  try {
    const oldPath = renaming;
    // Release the WebView's WAV handle before moving the directory on Windows.
    clearPlayer();
    const row = await invoke('rename_recording', { path: oldPath, name: el('rename-input').value });
    ++refreshGeneration;
    rows = rows.filter(v => recordingKey(v.directory) !== recordingKey(oldPath));
    closeRename();
    select(row);
    await refresh();
    el('rename').focus();
  } catch (error) {
    el('rename-error').textContent = String(error);
    el('rename-error').hidden = false;
    el('rename-input').focus();
  } finally {
    busy = false;
    el('rename-save').disabled = false;
    el('rename-cancel').disabled = false;
  }
});
action('input-toggle', async () => {
  inputPending = true;
  updateDeviceAvailability();
  try {
    await flushGain();
    if (!state.engine.active) await save();
    await invoke('input_enable', { enabled: !state.engine.active });
    // Keep device choices locked until the status confirms the running input.
    await poll();
  } finally {
    inputPending = false;
    updateDeviceAvailability();
  }
}, false);
async function toggleRecording() {
  const stopping = !!state.engine.recording || !!state.video?.status?.active;
  recordingPending = !stopping;
  el('gain').disabled = true;
  el('video-enabled').disabled = true;
  el('video-audio-offset-ms').disabled = true;
  el('follow-spout-recording').disabled = true;
  try {
    await flushGain();
    await invoke('record_control', { recording: !stopping });
  } catch (error) { recordingPending = false; throw error; }
  if (stopping) setTimeout(() => refresh().catch(notice), 900);
}
action('record-toggle', toggleRecording);
action('capture-stop', async () => { if (state?.engine.recording || state?.video?.status?.active) await toggleRecording(); });
el('capture-return').addEventListener('click', () => switchWorkspace(captureWorkspace));
el('capture-open-settings').addEventListener('click', () => switchWorkspace('settings'));
for (const name of workspaceNames) {
  el(`tab-${name}`).addEventListener('click', () => switchWorkspace(name));
  el(`tab-${name}`).addEventListener('keydown', async event => {
    if (!['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const available = workspaceNames.filter(value => !el(`tab-${value}`).disabled);
    const index = available.indexOf(name);
    const next = event.key === 'Home' ? available[0] : event.key === 'End' ? available.at(-1) : available[(index + (event.key === 'ArrowDown' ? 1 : -1) + available.length) % available.length];
    if (!next) return;
    el(`tab-${next}`).focus();
    await switchWorkspace(next);
    if (workspace === next) el(`tab-${next}`).focus();
  });
}
action('obs-save', async () => {
  await invoke('obs_link_configure', { value: { enabled: el('obs-enabled').checked, host: el('obs-host').value, port: Number(el('obs-port').value), password: el('obs-password').value } });
  applyObsSettings((await invoke('studio_status')).obs_link);
});
action('monitor-toggle', () => invoke('monitor_enable', { enabled: !monitorEnabled, endpoint: el('monitor-device').value }));
action('choose-root', async () => { const r = await invoke('choose_folder', { purpose: 'recordings' }); if (r?.config) { applyConfig(r.config); rows = []; selected = undefined; await refresh(); } });
action('open-session', async () => { const r = await invoke('choose_folder', { purpose: 'session' }); if (r?.session) { rows = rows.filter(v => v.directory !== r.session.directory); rows.unshift(r.session); select(r.session); } else if (r?.config) { applyConfig(r.config); await refresh(); } });
action('open-recordings', () => invoke('reveal_recordings_root'));
action('refresh', refresh); action('play-video', playVideo); action('play-processed', () => play(false)); action('play-original', () => play(true)); action('reveal', () => invoke('reveal_recording', { path: selected.directory }));
action('render', () => invoke('reprocess_recording', { path: selected.directory, options: { gain_db: Number(el('render-gain').value), source_mode: el('source-mode').value } })); action('cancel', () => invoke('cancel_reprocess'));
el('gain').addEventListener('input', () => {
  el('gain-value').value = `${el('gain').value} dB`;
  pendingGain = Number(el('gain').value);
  if (!gainTimer) gainTimer = setTimeout(() => flushGain().catch(notice), 50);
});
el('follow-spout-recording').addEventListener('change', saveSpoutRecordingSetting);
el('video-audio-offset-ms').addEventListener('change', saveVideoAudioOffset);
el('microphone').addEventListener('change', () => {
  if (!config || inputPending || state?.engine?.active) return;
  const value = el('microphone').value;
  if (value && value !== AUTO_MICROPHONE) lastManualEndpointId = value;
  persistDeviceSettings();
});
for (const id of ['channel', 'monitor-device', 'save-raw', 'follow-vrchat-mute']) el(id).addEventListener('change', persistDeviceSettings);
for (const id of ['save-settings', 'obs-settings', 'reprocess-settings']) {
  const key = `vsm.${id}.open`;
  try { el(id).open = localStorage.getItem(key) === 'true'; } catch { /* Storage may be unavailable. */ }
  el(id).addEventListener('toggle', () => {
    try { localStorage.setItem(key, String(el(id).open)); } catch { /* Keep disclosures usable without storage. */ }
  });
}
el('player').addEventListener('error', () => { if (el('player').getAttribute('src')) notice('音声を再生できませんでした。保存場所からWAVを確認できます。'); });
el('video-player').addEventListener('error', () => {
  releaseGameAudio();
  if (el('video-player').getAttribute('src')) notice('動画を再生できませんでした。保存場所からMP4を確認できます。');
});
el('video-player').addEventListener('volumechange', syncVideoAudio);
for (const id of ['video-mic-audio', 'video-game-audio']) el(id).addEventListener('change', syncVideoAudio);
el('game-audio-player').addEventListener('loadedmetadata', () => {
  if (!gameAudioKey || !el('game-audio-player').getAttribute('src') || !gameAudioVisible()) return;
  gameAudioReady = true;
  setGameAudioStatus('');
  syncGameAudio(true);
});
el('game-audio-player').addEventListener('error', () => {
  if (gameAudioKey && el('game-audio-player').getAttribute('src')) failGameAudio(el('game-audio-player').error?.message || '音声ファイルを読み込めません');
});
el('video-player').addEventListener('play', () => { videoBuffering = true; prepareVideoAudio(); ensureGameAudio(); syncGameAudio(true); });
el('video-player').addEventListener('playing', () => { videoBuffering = false; syncGameAudio(true); });
for (const event of ['pause', 'waiting', 'stalled', 'ended']) el('video-player').addEventListener(event, () => { videoBuffering = true; el('game-audio-player').pause(); });
el('video-player').addEventListener('seeking', () => { videoBuffering = true; syncGameAudio(true); });
el('video-player').addEventListener('seeked', () => {
  const video = el('video-player');
  videoBuffering = !video.paused && video.readyState < 3;
  syncGameAudio(true);
});
for (const event of ['timeupdate', 'ratechange', 'loadedmetadata']) el('video-player').addEventListener(event, () => syncGameAudio());
async function initialize() { await poll(); const devices = await invoke('audio_devices'); vrchatMicrophone = devices.vrchat_microphone; for (const [key, id] of [['inputs','microphone'], ['outputs','monitor-device']]) { for (const d of devices[key] || []) { const option = document.createElement('option'); option.value = d.endpoint_id || d.id; option.textContent = `${d.name || d.friendly_name}${d.supported === false ? '（形式未対応）' : ''}`; option.disabled = d.supported === false; el(id).append(option); } } applyConfig(state.config); applyObsSettings(state.obs_link); if (devices.message) notice(devices.message); await refresh(); }
initialize().catch(notice).finally(() => { setInterval(() => { if (!busy) poll().catch(notice); }, 700); });
