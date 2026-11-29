'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const WEB_DIR = path.resolve(__dirname, '..', 'web');
const INDEX_HTML_PATH = path.join(WEB_DIR, 'index.html');
const APP_JS_PATH = process.env.VSM_TEST_APP_JS
  ? path.resolve(process.env.VSM_TEST_APP_JS)
  : path.join(WEB_DIR, 'app.js');

class MockElement {
  constructor(tagName, id = '') {
    this.tagName = tagName.toUpperCase();
    this.id = id;
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this.textContent = '';
    this.title = '';
    this.placeholder = '';
    this.tabIndex = 0;
    this.open = false;
    this.parentElement = null;
    this.children = [];
    this.options = [];
    this.style = {};
    this.dataset = {};
    this.attributes = new Map();
    this.listeners = new Map();
    this._classes = new Set();
    this.classList = {
      add: (...names) => names.forEach(n => this._classes.add(n)),
      remove: (...names) => names.forEach(n => this._classes.delete(n)),
      toggle: (name, force) => {
        const shouldHave = force === undefined ? !this._classes.has(name) : !!force;
        if (shouldHave) this._classes.add(name);
        else this._classes.delete(name);
        return shouldHave;
      },
      contains: name => this._classes.has(name),
    };
    this.firstChild = { textContent: '' };

    // Media element state
    this._src = '';
    this._muted = false;
    this._volume = 1;
    this.paused = true;
    this.ended = false;
    this.seeking = false;
    this.currentTime = 0;
    this.duration = 12;
    this.playbackRate = 1;
    this.readyState = 4;
    this._volumeChangeScheduled = false;
  }

  get className() {
    return [...this._classes].join(' ');
  }

  set className(value) {
    this._classes = new Set(String(value || '').split(/\s+/).filter(Boolean));
  }

  get src() {
    return this._src;
  }

  set src(value) {
    this._src = String(value || '');
    if (this._src) this.attributes.set('src', this._src);
    else this.attributes.delete('src');
  }

  get muted() {
    return this._muted;
  }

  set muted(value) {
    const next = !!value;
    if (this._muted === next) return;
    this._muted = next;
    this._scheduleVolumeChange();
  }

  get volume() {
    return this._volume;
  }

  set volume(value) {
    const next = Number(value);
    if (!Number.isFinite(next) || this._volume === next) return;
    this._volume = next;
    this._scheduleVolumeChange();
  }

  _scheduleVolumeChange() {
    if (this.tagName !== 'VIDEO' && this.tagName !== 'AUDIO') return;
    if (this._volumeChangeScheduled) return;
    this._volumeChangeScheduled = true;
    // HTML queues volumechange as a media element task, after current microtasks.
    setImmediate(() => {
      this._volumeChangeScheduled = false;
      this.dispatchEvent({ type: 'volumechange' });
    });
  }

  append(...nodes) {
    for (const node of nodes) {
      if (node && typeof node === 'object') {
        node.parentElement = this;
        this.children.push(node);
        if (this.tagName === 'SELECT' && node.tagName === 'OPTION') {
          this.options.push(node);
          if (!this.value) this.value = node.value;
        }
      }
    }
  }

  replaceChildren(...nodes) {
    this.children = [];
    if (this.tagName === 'SELECT') this.options = [];
    this.append(...nodes);
  }

  querySelector(selector) {
    if (selector === '.label') return this._labelNode || null;
    if (selector.startsWith('.')) {
      const cls = selector.slice(1);
      let child = this.children.find(c => c.classList?.contains(cls));
      if (!child) {
        child = new MockElement('span');
        child.classList.add(cls);
        this.append(child);
      }
      return child;
    }
    return null;
  }

  setAttribute(name, value) {
    const str = String(value);
    this.attributes.set(name, str);
    if (name === 'src') this._src = str;
  }

  getAttribute(name) {
    if (name === 'src') return this._src || null;
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  removeAttribute(name) {
    this.attributes.delete(name);
    if (name === 'src') this._src = '';
  }

  toggleAttribute(name, force) {
    const has = this.attributes.has(name);
    const next = force === undefined ? !has : !!force;
    if (next) this.attributes.set(name, '');
    else this.attributes.delete(name);
    return next;
  }

  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }

  dispatchEvent(event) {
    const evt = typeof event === 'string' ? { type: event } : event;
    evt.target ||= this;
    evt.preventDefault ||= () => {};
    const handlers = this.listeners.get(evt.type) || [];
    for (const fn of [...handlers]) fn.call(this, evt);
    return true;
  }

  focus() {}
  select() {}

  load() {
    if (this._src) {
      this.readyState = 4;
    }
  }

  play() {
    this.playCount = (this.playCount || 0) + 1;
    this.paused = false;
    this.ended = false;
    this.dispatchEvent({ type: 'play' });
    if (this.paused) {
      // As in browsers, a pause during the play event aborts the pending play().
      const error = new Error('The play() request was interrupted by a call to pause()');
      error.name = 'AbortError';
      return Promise.reject(error);
    }
    this.dispatchEvent({ type: 'playing' });
    return Promise.resolve();
  }

  pause() {
    if (!this.paused) {
      this.paused = true;
      this.dispatchEvent({ type: 'pause' });
    } else {
      this.paused = true;
    }
  }

  getContext() {
    return { drawImage() {} };
  }
}

function buildDomFromHtml(html) {
  const elements = new Map();
  const tagRegex = /<([a-zA-Z0-9-]+)\b([^>]*)\bid="([^"]+)"([^>]*)>/g;
  let match;
  while ((match = tagRegex.exec(html)) !== null) {
    const [, tag, before, id, after] = match;
    const attrs = `${before} ${after}`;
    const elem = new MockElement(tag, id);
    if (/\bhidden\b/.test(attrs)) elem.hidden = true;
    if (/\bdisabled\b/.test(attrs)) elem.disabled = true;
    if (/\bchecked\b/.test(attrs)) elem.checked = true;
    const valueMatch = attrs.match(/\bvalue="([^"]*)"/);
    if (valueMatch) elem.value = valueMatch[1];
    const crossOriginMatch = attrs.match(/\bcrossorigin="([^"]*)"/);
    if (crossOriginMatch) elem.setAttribute('crossorigin', crossOriginMatch[1]);
    if (tag.toLowerCase() === 'select' && id === 'microphone') {
      const opt = new MockElement('option');
      opt.value = '__vsm_vrchat_auto';
      opt.textContent = '自動（VRChatと同じ）';
      elem.append(opt);
    }
    elements.set(id, elem);
  }
  return elements;
}

async function flushAsync(turns = 6) {
  for (let i = 0; i < turns; i++) {
    await new Promise(resolve => setImmediate(resolve));
  }
}

function createHarness({ withAudioContext = true, gameAudioError = null, audioFailures = {}, videoConnection = { state: 'connected', width: 1920, height: 1080 } } = {}) {
  const html = fs.readFileSync(INDEX_HTML_PATH, 'utf8');
  const code = fs.readFileSync(APP_JS_PATH, 'utf8');
  const elements = buildDomFromHtml(html);

  const takes = [
    {
      directory: 'C:/takes/20261017-120000',
      name: '20261017-120000',
      kind: 'native_obs_ring_take',
      status: 'stopped',
      can_reprocess: true,
      raw_saved: true,
      has_game_audio: true,
      video_path: 'C:/takes/20261017-120000/video.mp4',
      audio_path: 'C:/takes/20261017-120000/live-output.wav',
      message: '原音と位置データから再処理できます',
      config: { gain_db: -18 },
    },
    {
      directory: 'C:/takes/20261017-120500',
      name: '20261017-120500',
      kind: 'native_obs_ring_take',
      status: 'stopped',
      can_reprocess: true,
      raw_saved: true,
      has_game_audio: true,
      video_path: 'C:/takes/20261017-120500/video.mp4',
      audio_path: 'C:/takes/20261017-120500/live-output.wav',
      message: '原音と位置データから再処理できます',
      config: { gain_db: -18 },
    },
    {
      directory: 'C:/takes/20261017-121000',
      name: '20261017-121000',
      kind: 'native_obs_ring_take',
      status: 'stopped',
      can_reprocess: true,
      raw_saved: true,
      has_game_audio: false,
      video_path: 'C:/takes/20261017-121000/video.mp4',
      audio_path: 'C:/takes/20261017-121000/live-output.wav',
      message: '原音と位置データから再処理できます',
      config: { gain_db: -18 },
    },
  ];

  // Injected failures count down, so the next user action can retry.
  const audio = { contexts: [], sources: [], gains: [], failures: { context: 0, connect: 0, resume: 0, ...audioFailures } };
  class MockAudioContext {
    constructor() {
      if (audio.failures.context > 0) {
        audio.failures.context--;
        throw new Error('injected AudioContext failure');
      }
      this.state = 'suspended';
      this.destination = { kind: 'destination' };
      this.onstatechange = null;
      audio.contexts.push(this);
    }
    setState(state) {
      this.state = state;
      if (this.onstatechange) this.onstatechange();
    }
    createMediaElementSource(mediaElement) {
      // Browsers permit only one MediaElementAudioSourceNode per element.
      if (audio.sources.some(source => source.mediaElement === mediaElement)) {
        const error = new Error('HTMLMediaElement already connected to a MediaElementSourceNode');
        error.name = 'InvalidStateError';
        throw error;
      }
      const source = {
        mediaElement,
        context: this,
        connectedTo: null,
        connect(target) {
          if (audio.failures.connect > 0) {
            audio.failures.connect--;
            throw new Error('injected connect failure');
          }
          this.connectedTo = target;
          return target;
        },
      };
      audio.sources.push(source);
      return source;
    }
    createGain() {
      const node = {
        gain: { value: 1 },
        connectedTo: null,
        connect(target) {
          this.connectedTo = target;
          return target;
        },
      };
      audio.gains.push(node);
      return node;
    }
    resume() {
      if (audio.failures.resume > 0) {
        audio.failures.resume--;
        return Promise.reject(new Error('injected resume rejection'));
      }
      this.setState('running');
      return Promise.resolve();
    }
  }

  const storage = new Map([['vsm.workspace', 'library']]);
  const invokeCalls = [];
  const invoke = async (cmd, args = {}) => {
    invokeCalls.push({ cmd, args });
    switch (cmd) {
      case 'studio_status':
        return {
          config: {
            input_mode: 'vrchat',
            endpoint_id: '',
            channel: 0,
            gain_db: -18,
            save_raw: true,
            follow_vrchat_mute: true,
            output_root: 'C:/takes',
            monitor_endpoint: '',
          },
          engine: {
            active: false,
            recording: false,
            gain_locked: false,
            archive_state: 'idle',
            last_directory: takes[0].directory,
            vrchat_mute: { enabled: true, known: true, muted: false },
          },
          video: {
            enabled: true,
            follow_spout_recording: false,
            audio_offset_ms: 0,
            connection: videoConnection,
            status: { active: false, state: 'saved', error: '' },
            spout_recording: { state: 'input_waiting', error: '' },
          },
          obs_link: { enabled: false, host: '127.0.0.1', port: 4455, password_set: false, status: { state: 'off' } },
          monitor_enabled: false,
          monitor: { ready: false, error: '' },
          render: { active: false, progress: 0, message: '' },
          fixture: false,
        };
      case 'audio_devices':
        return {
          inputs: [{ endpoint_id: 'mic-1', name: 'Test Mic', supported: true }],
          outputs: [{ endpoint_id: 'out-1', name: 'Test Headphones', supported: true }],
          vrchat_microphone: { endpoint_id: 'mic-1', name: 'Test Mic' },
        };
      case 'audio_levels':
        return { active: false, peaks: [0, 0, 0] };
      case 'recordings':
        return takes;
      case 'recording_video':
        return `${args.path}/video.mp4`;
      case 'recording_game_audio':
        if (gameAudioError) throw new Error(gameAudioError);
        return `${args.path}/vrchat-audio.m4a`;
      case 'recording_audio':
        return `${args.path}/live-output.wav`;
      default:
        return {};
    }
  };

  const document = {
    hidden: false,
    activeElement: null,
    getElementById(id) {
      if (!elements.has(id)) {
        elements.set(id, new MockElement('div', id));
      }
      return elements.get(id);
    },
    createElement(tag) {
      return new MockElement(tag);
    },
    addEventListener() {},
  };

  const windowObj = {
    __TAURI__: {
      core: {
        invoke,
        convertFileSrc: (filePath, protocol = 'asset') => `http://${protocol}.localhost/${encodeURIComponent(filePath)}`,
      },
    },
    document,
    localStorage: {
      getItem: key => (storage.has(key) ? storage.get(key) : null),
      setItem: (key, val) => storage.set(key, String(val)),
    },
    performance: { now: () => 1000 },
    setInterval: () => 1,
    clearInterval: () => {},
    setTimeout: fn => {
      queueMicrotask(fn);
      return 1;
    },
    clearTimeout: () => {},
    queueMicrotask,
    scrollTo: () => {},
    scrollY: 0,
  };
  if (withAudioContext) {
    windowObj.AudioContext = MockAudioContext;
  }
  windowObj.window = windowObj;

  const context = vm.createContext(windowObj);
  vm.runInContext(code, context, { filename: APP_JS_PATH });

  const video = elements.get('video-player');
  const game = elements.get('game-audio-player');
  const micCheck = elements.get('video-mic-audio');
  const gameCheck = elements.get('video-game-audio');

  // A captured element is heard only through a connected, running graph.
  const isMicAudible = () => {
    const elementAudible = !video.muted && video.volume > 0;
    const source = audio.sources.find(node => node.mediaElement === video);
    if (!source) return elementAudible;
    const gain = source.connectedTo;
    return elementAudible && !!gain && gain.connectedTo === source.context.destination
      && source.context.state === 'running' && gain.gain.value > 0;
  };
  const isGameAudible = () => !game.muted && game.volume > 0;

  // Simulate browser native <video controls> mute button click:
  // In standard HTML5 <video controls>, clicking the mute icon toggles `video.muted`.
  const clickNativeMuteToggle = async () => {
    video.muted = !video.muted;
    await flushAsync();
  };

  // Simulate browser native <video controls> volume slider drag:
  // In Chromium/WebView2, dragging the volume slider sets `video.volume = v`
  // and if `v > 0` while `video.muted` was true, Chromium un-mutes `video.muted = false`.
  const dragNativeVolumeSlider = async newVolume => {
    video.volume = newVolume;
    if (newVolume > 0 && video.muted) {
      video.muted = false;
    }
    await flushAsync();
  };

  const setCheckbox = async (checkbox, checked) => {
    checkbox.checked = checked;
    checkbox.dispatchEvent({ type: 'change' });
    await flushAsync();
  };

  const selectTake = async index => {
    const takeButtons = elements.get('recordings').children;
    takeButtons[index].dispatchEvent({ type: 'click' });
    await flushAsync();
  };

  return {
    elements,
    video,
    game,
    micCheck,
    gameCheck,
    audio,
    status: elements.get('game-audio-state'),
    notice: elements.get('notice'),
    enableAudioContext: () => { windowObj.AudioContext = MockAudioContext; },
    invokeCalls,
    isMicAudible,
    isGameAudible,
    clickNativeMuteToggle,
    dragNativeVolumeSlider,
    setCheckbox,
    selectTake,
    flushAsync,
  };
}

test('index.html configures crossorigin="anonymous" on #video-player for Web Audio compatibility', () => {
  const html = fs.readFileSync(INDEX_HTML_PATH, 'utf8');
  const elements = buildDomFromHtml(html);
  const video = elements.get('video-player');
  assert.equal(video.getAttribute('crossorigin'), 'anonymous');
});

test('missing Proton bridge shows its setup action in the visible video status and preview', async () => {
  const hint = 'VRChatと同じProton環境でSpout2PWが起動していません。起動オプションを確認してください';
  const h = createHarness({ videoConnection: { state: 'bridge_missing', error: hint, hint } });
  await h.flushAsync();
  assert.equal(h.elements.get('video-state').textContent, 'Spout2PWの準備が必要です');
  assert.equal(h.elements.get('video-preview-hint').textContent, hint);
});

test('both sources ON: native controls mute silences both tracks and unmute restores both', async () => {
  const h = createHarness();
  await h.flushAsync();

  await h.video.play();
  await h.flushAsync();

  assert.equal(h.micCheck.checked, true);
  assert.equal(h.gameCheck.checked, true);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), true);

  // Mute via standard <video controls>
  await h.clickNativeMuteToggle();
  assert.equal(h.video.muted, true);
  assert.equal(h.isMicAudible(), false, 'mic must be silent when master-muted');
  assert.equal(h.isGameAudible(), false, 'VRChat audio must also be silent when master-muted');
  assert.equal(h.micCheck.checked, true, 'mic checkbox must stay checked');
  assert.equal(h.gameCheck.checked, true, 'VRChat audio checkbox must stay checked');

  // Unmute via standard <video controls>
  await h.clickNativeMuteToggle();
  assert.equal(h.video.muted, false);
  assert.equal(h.isMicAudible(), true, 'mic must resume when unmuted');
  assert.equal(h.isGameAudible(), true, 'VRChat audio must resume when unmuted');
  assert.equal(h.micCheck.checked, true);
  assert.equal(h.gameCheck.checked, true);
});

test('mic OFF / game ON: volume slider, mute/unmute, seek, pause/resume keep mic silent and checkboxes consistent', async () => {
  const h = createHarness();
  await h.flushAsync();
  await h.video.play();
  await h.flushAsync();

  // Turn mic OFF, keep game ON
  await h.setCheckbox(h.micCheck, false);
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, true);
  assert.equal(h.isMicAudible(), false, 'mic must be silent when unchecked');
  assert.equal(h.isGameAudible(), true, 'game audio must remain audible');
  assert.equal(h.video.muted, false, 'standard video control should not display as master-muted while game audio is playing');

  // Drag volume slider on standard <video controls>
  await h.dragNativeVolumeSlider(0.45);
  assert.equal(h.micCheck.checked, false, 'mic checkbox must remain unchecked after volume change');
  assert.equal(h.gameCheck.checked, true);
  assert.equal(h.isMicAudible(), false, 'mic must NOT become audible when adjusting volume slider');
  assert.equal(h.isGameAudible(), true, 'game audio must stay audible at new volume');
  assert.equal(h.game.volume, 0.45);

  // Mute via standard <video controls>
  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), false, 'game audio must mute when standard controls mute is clicked');
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, true);

  // Unmute via standard <video controls>
  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false, 'mic must stay silent after unmuting standard controls');
  assert.equal(h.isGameAudible(), true, 'only game audio should resume after unmuting standard controls');
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, true);

  // Seek, pause, and resume
  h.video.seeking = true;
  h.video.currentTime = 5.5;
  h.video.dispatchEvent({ type: 'seeking' });
  h.video.seeking = false;
  h.video.dispatchEvent({ type: 'seeked' });
  await h.flushAsync();
  assert.equal(h.game.currentTime, 5.5);
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), true);

  h.video.pause();
  await h.flushAsync();
  assert.equal(h.game.paused, true);

  await h.video.play();
  await h.flushAsync();
  assert.equal(h.game.paused, false);
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), true);
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, true);
});

test('mic ON / game OFF and both OFF: volume, mute/unmute, seek, pause/resume, and take switch stay consistent', async () => {
  const h = createHarness();
  await h.flushAsync();
  await h.video.play();
  await h.flushAsync();

  // Mic ON, Game OFF
  await h.setCheckbox(h.gameCheck, false);
  assert.equal(h.micCheck.checked, true);
  assert.equal(h.gameCheck.checked, false);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), false);

  await h.dragNativeVolumeSlider(0.6);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), false, 'game audio must stay silent when unchecked');
  assert.equal(h.game.volume, 0.6);

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false, 'mic must mute when standard controls mute is clicked');
  assert.equal(h.isGameAudible(), false);

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), true, 'mic must return when unmuted');
  assert.equal(h.isGameAudible(), false, 'game audio must stay silent when unmuted');

  // Both OFF
  await h.setCheckbox(h.micCheck, false);
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, false);
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), false);

  await h.dragNativeVolumeSlider(0.8);
  assert.equal(h.isMicAudible(), false, 'mic must remain silent when both are unchecked');
  assert.equal(h.isGameAudible(), false, 'game audio must remain silent when both are unchecked');

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), false);

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), false);
  assert.equal(h.micCheck.checked, false);
  assert.equal(h.gameCheck.checked, false);

  // Switch to another take while muted/configured and verify checkbox display and actual sound match
  await h.clickNativeMuteToggle(); // mute Take 1 before switching
  assert.equal(h.video.muted, true);
  await h.selectTake(1);
  assert.equal(h.video.muted, false);
  assert.equal(h.micCheck.checked, true);
  assert.equal(h.gameCheck.checked, true);
  assert.equal(h.isMicAudible(), true, 'switching takes resets checkboxes to ON and makes mic audible');
  assert.equal(h.isGameAudible(), true, 'switching takes resets checkboxes to ON and makes game audio audible');
  assert.equal(h.game.volume, 0.8, 'switching takes preserves player volume across both tracks');
});

test('failed game audio load keeps game audio muted and checkbox disabled across volume/mute changes', async () => {
  const h = createHarness({ gameAudioError: 'missing track' });
  await h.flushAsync();

  assert.equal(h.gameCheck.disabled, true);
  assert.equal(h.isGameAudible(), false);
  assert.equal(h.isMicAudible(), true);

  await h.dragNativeVolumeSlider(0.5);
  assert.equal(h.isGameAudible(), false);
  assert.equal(h.isMicAudible(), true);

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.isGameAudible(), false);

  await h.clickNativeMuteToggle();
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), false);
});

const playResult = video => video.play().then(() => 'played', error => error.name);

function assertPausedWithError(h, pattern) {
  assert.equal(h.video.paused, true, 'video must pause instead of playing an unselected mix');
  assert.equal(h.game.paused, true, 'VRChat audio must not play alone');
  assert.equal(h.status.hidden, false);
  assert.match(h.status.textContent, /もう一度再生すると再試行します/);
  assert.match(h.status.textContent, pattern);
  assert.match(h.notice.textContent, pattern);
}

test('without Web Audio a two-track take pauses with an explicit error, keeps the selection, and retries on play', async () => {
  const h = createHarness({ withAudioContext: false });
  await h.flushAsync();
  const gamePlays = h.game.playCount || 0;

  assert.equal(await playResult(h.video), 'AbortError');
  await h.flushAsync();
  assertPausedWithError(h, /Web Audio/);
  assert.equal(h.game.playCount || 0, gamePlays, 'VRChat audio must never start without the microphone route');
  assert.equal(h.micCheck.checked, true);
  assert.equal(h.gameCheck.checked, true);

  // Standard controls still work while paused; they must not unpause or unmute anything.
  await h.clickNativeMuteToggle();
  await h.clickNativeMuteToggle();
  assert.equal(h.video.paused, true);
  assert.equal(h.game.paused, true);

  h.enableAudioContext();
  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assert.equal(h.video.paused, false);
  assert.equal(h.game.paused, false);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), true);
  assert.equal(h.status.hidden, true, 'a successful retry clears the failure');
});

test('AudioContext creation failure and resume rejection pause playback; each next play retries', async () => {
  const h = createHarness({ audioFailures: { context: 1, resume: 1 } });
  await h.flushAsync();

  assert.equal(await playResult(h.video), 'AbortError');
  await h.flushAsync();
  assertPausedWithError(h, /injected AudioContext failure/);
  assert.equal(h.audio.contexts.length, 0);

  // The context now exists, but resume() rejects after play has started.
  const gamePlays = h.game.playCount || 0;
  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assertPausedWithError(h, /injected resume rejection/);
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.game.playCount || 0, gamePlays, 'VRChat audio must wait for the running microphone route');

  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assert.equal(h.audio.contexts.length, 1, 'the created context is reused');
  assert.equal(h.audio.sources.length, 1);
  assert.equal(h.video.paused, false);
  assert.equal(h.game.paused, false);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), true);
  assert.equal(h.status.hidden, true);
});

test('a connection failure never leaves the captured video silent: the retry reuses its only source node', async () => {
  const h = createHarness({ audioFailures: { connect: 1 } });
  await h.flushAsync();

  assert.equal(await playResult(h.video), 'AbortError');
  await h.flushAsync();
  assertPausedWithError(h, /injected connect failure/);
  assert.equal(h.audio.sources.length, 1, 'the element is captured by its first source');
  assert.equal(h.isMicAudible(), false);

  // A second createMediaElementSource would throw InvalidStateError in browsers.
  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assert.equal(h.audio.sources.length, 1);
  assert.equal(h.video.paused, false);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), true);

  await h.setCheckbox(h.micCheck, false);
  assert.equal(h.isMicAudible(), false);
  assert.equal(h.video.muted, false, 'mic selection must not use the standard mute');
  assert.equal(h.isGameAudible(), true);
});

test('an audio output that stops during playback pauses with an error instead of playing silently', async () => {
  const h = createHarness();
  await h.flushAsync();
  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assert.equal(h.isMicAudible(), true);

  h.audio.contexts[0].setState('suspended');
  await h.flushAsync();
  assertPausedWithError(h, /suspended/);

  assert.equal(await playResult(h.video), 'played');
  await h.flushAsync();
  assert.equal(h.video.paused, false);
  assert.equal(h.isMicAudible(), true);
  assert.equal(h.isGameAudible(), true);
  assert.equal(h.status.hidden, true);
});

test('single-track video plays natively without Web Audio and keeps standard controls', async () => {
  for (const withAudioContext of [true, false]) {
    const h = createHarness({ withAudioContext });
    await h.flushAsync();
    await h.selectTake(2);
    assert.equal(h.elements.get('video-audio-controls').hidden, true);
    assert.equal(await playResult(h.video), 'played');
    await h.flushAsync();
    assert.equal(h.video.paused, false);
    assert.equal(h.audio.contexts.length, 0, 'a single-track take is not captured');
    assert.equal(h.isMicAudible(), true);
    assert.equal(h.status.hidden, true);
    await h.clickNativeMuteToggle();
    assert.equal(h.isMicAudible(), false);
    await h.clickNativeMuteToggle();
    assert.equal(h.isMicAudible(), true);
  }
});
