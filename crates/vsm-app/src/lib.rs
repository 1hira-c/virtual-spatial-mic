//! GUI-independent application control. Disk formats and capture clocks stay in their owning crates.
#[cfg(target_os = "linux")]
mod linux_spout;
mod service;
#[cfg(test)]
mod spout_integration_tests;
mod spout_recording;
mod video;
mod video_connection;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
pub use service::*;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use vsm_core::session;
use vsm_live::{
    engine::Engine,
    monitor::Monitor,
    obs_link::{self, ObsLink, ObsLinkConfig, ObsRecording},
};
struct Render {
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<Value>>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Render {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
pub struct Studio {
    config: Value,
    settings_path: PathBuf,
    fixture: Value,
    engine: Option<Engine>,
    input_device: Value,
    input_stopping: bool,
    monitor: Arc<Mutex<Option<Monitor>>>,
    render: Option<Render>,
    sessions: HashSet<PathBuf>,
    output_roots: HashSet<PathBuf>,
    // Kept apart from `config`, which is copied into every take's session.json.
    obs_settings: Value,
    obs_settings_path: PathBuf,
    obs_link: Option<ObsLink>,
    obs: ObsRecording,
    video: video::VideoRecording,
    spout: spout_recording::SpoutRecording,
    closing: Arc<AtomicBool>,
}
impl Studio {
    fn authorize(&self, path: &str) -> Result<PathBuf> {
        let p = Path::new(path).canonicalize()?;
        ensure!(
            self.sessions.contains(&p),
            "一覧またはフォルダー選択から録音を選んでください"
        );
        Ok(p)
    }
    fn running(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| !e.finished())
    }
    fn rendering(&self) -> bool {
        self.render
            .as_ref()
            .is_some_and(|r| r.worker.as_ref().is_some_and(|w| !w.is_finished()))
    }
    fn obs_connected(&self) -> bool {
        self.obs_link
            .as_ref()
            .is_some_and(|l| l.status()["state"] == "connected")
    }
    fn begin_video(&mut self, source: &str) -> Result<()> {
        ensure!(
            !self.input_stopping,
            "入力の停止が完了するまでお待ちください"
        );
        ensure!(self.running(), "先に入力を有効にしてください");
        ensure!(
            self.obs_settings["enabled"] != true,
            "単体で動画を録るときは、OBS連携をOFFにしてください"
        );
        let engine = self.engine.as_ref().unwrap();
        let status = engine.status();
        ensure!(
            status["recording"] != true && status["gain_locked"] != true,
            "収録・保存が完了してから録画を開始してください"
        );
        let root = PathBuf::from(self.config["output_root"].as_str().unwrap());
        let started = self.video.begin(&root)?;
        let name = self.video.recording_name();
        if let Err(error) = engine.command(json!({"event":"recording_started","source":source,"qpc_ns":started,"recording_name":name,"video_path":"video.mp4"})) {
            let _ = self.video.finish(vsm_live::clock::now_ns());
            return Err(error);
        }
        self.spout.recording_started();
        Ok(())
    }
    fn stop_video(&mut self, cutoff: i64) -> Result<()> {
        self.stop_video_with_reason(cutoff, "standalone_video_stopped")
    }
    fn stop_video_with_reason(&mut self, cutoff: i64, reason: &str) -> Result<()> {
        if !self.video.recording() {
            return Ok(());
        }
        let cutoff = self.video.cutoff(cutoff);
        let command = self.engine.as_ref().map(|engine| engine.command(json!({"event":"recording_stopped","source":"studio","qpc_ns":cutoff,"video_path":"video.mp4","stop_reason":reason}))).transpose();
        let finalized = self.video.finish_with_reason(cutoff, reason);
        finalized?;
        command.map(|_| ())
    }
    fn reconcile_spout(&mut self, at: i64, present: Option<bool>, ready: bool) {
        if self.closing.load(Ordering::Relaxed) {
            return;
        }
        let allowed = !self.input_stopping
            && self.video.follows_spout()
            && self.video.enabled()
            && self.running()
            && self.obs_settings["enabled"] != true;
        // The recording receiver checks the actual sender registry each read.
        // Its explicit sender-ended result is newer than the inventory cache;
        // once that receiver has ended, a returned sender belongs to a new take.
        let present = if allowed && self.video.sender_ended() {
            Some(false)
        } else {
            present
        };
        let idle = self.engine.as_ref().is_some_and(|engine| {
            let status = engine.status();
            status["recording"] != true
                && status["gain_locked"] != true
                && status["archive_state"] != "failed"
        });
        let action = self.spout.sample(
            at,
            allowed,
            present,
            ready && idle && !self.video.finalizing(),
            self.video.recording(),
        );
        match action {
            Some(spout_recording::Action::Start) => {
                if let Err(error) = self.begin_video("spout") {
                    self.spout.start_failed(format!("{error:#}"));
                }
            }
            Some(spout_recording::Action::Stop { cutoff_ns }) => {
                if let Err(error) = self.stop_video_with_reason(cutoff_ns, "spout_output_off") {
                    self.spout.stop_failed(format!("{error:#}"));
                }
            }
            None => {}
        }
        // A sender disappearing is given time to reach the OFF debounce above.
        // Other failures seal the take once and require another OFF→ON/arming.
        let expected_end = allowed && self.video.sender_ended() && present != Some(true);
        if self.video.recording()
            && (!self.running()
                || (self.video.failed() && !expected_end)
                || self
                    .engine
                    .as_ref()
                    .is_some_and(|e| e.status()["archive_state"] == "failed"))
        {
            self.spout.recording_failed();
            let _ = self.stop_video_with_reason(at, "standalone_video_failed");
        }
    }
    fn spout_status(&self) -> Value {
        let state = if !self.video.follows_spout() || !self.video.enabled() {
            "off"
        } else if self.obs_settings["enabled"] == true {
            "obs_blocked"
        } else if !self.running() {
            "input_waiting"
        } else if self.video.recording() {
            "recording"
        } else if self.spout.error().is_some() {
            "failed"
        } else if self.spout.waiting_for_off() {
            "paused"
        } else {
            "waiting"
        };
        json!({"state":state,"error":self.spout.error().unwrap_or("")})
    }
    fn close(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        self.obs_link.take();
        let _ = self.stop_video(vsm_live::clock::now_ns());
        self.video.wait_saved();
        self.render.take();
        self.engine.take();
        self.monitor.lock().unwrap().take();
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.close();
    }
}
pub type Shared = Mutex<Studio>;
pub type CommandResult<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn plain(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(t) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{t}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).into()
    }
}

pub fn studio_status(app: &AppCore) -> CommandResult<Value> {
    let state = app.state();
    let s = state.lock().map_err(err)?;
    Ok(status_locked(&s))
}
fn status_locked(s: &Studio) -> Value {
    let mut video = s.video.status();
    video["spout_recording"] = s.spout_status();
    let mut engine = s
        .engine
        .as_ref()
        .map(Engine::status)
        .unwrap_or(json!({"active":false,"state":"stopped","message":"入力は無効です"}));
    engine["input_device"] = s.input_device.clone();
    let monitor = s.monitor.lock().unwrap();
    let o = &s.obs_settings;
    let obs = json!({"enabled":o["enabled"],"host":o["host"],"port":o["port"],"password_set":o["password"]!="","status":s.obs_link.as_ref().map(ObsLink::status).unwrap_or(json!({"state":"off"})),"obs_recording":s.obs.obs_active,"joined":s.obs.joined});
    json!({"video":video,"obs_link":obs,"config":s.config,"fixture":s.fixture.is_object(),"engine":engine,"monitor":monitor.as_ref().map(Monitor::status).unwrap_or(json!({"ready":false})),"monitor_enabled":monitor.is_some(),"render":s.render.as_ref().map(|r|r.state.lock().unwrap().clone()).unwrap_or(json!({"active":false})),"runtime":"Rust","input_stopping":s.input_stopping})
}

pub fn audio_levels(app: &AppCore) -> CommandResult<Value> {
    let state = app.state();
    let s = state.lock().map_err(err)?;
    Ok(
        json!({"active":s.running(),"peaks":s.engine.as_ref().map(Engine::audio_levels).unwrap_or([0.;3])}),
    )
}

pub fn audio_devices() -> CommandResult<Value> {
    #[cfg(windows)]
    {
        let mut devices = vsm_live::wasapi::devices().map_err(err)?;
        devices["vrchat_microphone"] = vsm_live::wasapi::vrchat_microphone()
            .unwrap_or_else(|error| json!({"error":format!("{error:#}")}));
        Ok(devices)
    }
    #[cfg(all(target_os = "linux", feature = "linux-native"))]
    {
        vsm_live::pipewire::devices().map_err(err)
    }
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
    {
        Ok(
            json!({"inputs":[],"outputs":[],"message":"このOSのライブ入力・出力は未対応です。保存済み録音を再処理できます。"}),
        )
    }
}

pub fn configure_gain(gain_db: f64, state: &Shared) -> CommandResult<f64> {
    let mut s = state.lock().map_err(err)?;
    if s.input_stopping {
        return Err("入力の停止が完了するまでお待ちください".into());
    }
    if s.video.recording()
        || s.video.finalizing()
        || s.engine
            .as_ref()
            .is_some_and(|engine| engine.status()["gain_locked"] == true)
    {
        return Err("収録・保存が完了してからゲインを変更してください".into());
    }
    let mut config = s.config.clone();
    config["gain_db"] = json!(gain_db);
    let config = session::settings(&config).map_err(err)?;
    if s.running() {
        s.engine.as_ref().unwrap().set_gain(gain_db).map_err(err)?;
    }
    s.config = config;
    session::save_settings(&s.settings_path, &s.config).map_err(err)?;
    Ok(gain_db)
}

pub fn configure(value: Value, state: &Shared) -> CommandResult<Value> {
    let mut s = state.lock().map_err(err)?;
    ensure_configurable(&s).map_err(err)?;
    let value = session::settings(&value).map_err(err)?;
    let root = PathBuf::from(value["output_root"].as_str().unwrap());
    if !s.output_roots.contains(&root) {
        return Err("保存先はフォルダー選択で指定してください".into());
    }
    session::save_settings(&s.settings_path, &value).map_err(err)?;
    s.config = value.clone();
    Ok(value)
}
fn ensure_configurable(s: &Studio) -> Result<()> {
    ensure!(!s.input_stopping, "入力の停止が完了するまでお待ちください");
    ensure!(
        !s.running(),
        "入力を無効にしてから録音設定を変更してください"
    );
    Ok(())
}

pub fn choose_folder(
    purpose: String,
    path: PathBuf,
    state: &Shared,
) -> CommandResult<Option<Value>> {
    if purpose != "recordings" && purpose != "session" {
        return Err("Invalid folder purpose".into());
    }
    if purpose == "recordings" {
        ensure_configurable(&*state.lock().map_err(err)?).map_err(err)?;
    }
    let picking_session = purpose == "session";
    // A recording folder has a manifest; a storage root contains recording folders.
    let is_session = path.join("session.json").is_file() || path.join("take.json").is_file();
    let mut s = state.lock().map_err(err)?;
    if picking_session {
        if !is_session {
            return Err(
                "session.json または take.json がある録音フォルダーを選んでください".into(),
            );
        }
        let info = session::inspect(&path).map_err(err)?;
        s.sessions.insert(path.canonicalize().map_err(err)?);
        Ok(Some(json!({"session":info})))
    } else {
        ensure_configurable(&s).map_err(err)?;
        s.output_roots.insert(PathBuf::from(plain(&path)));
        s.config["output_root"] = json!(plain(&path));
        session::save_settings(&s.settings_path, &s.config).map_err(err)?;
        Ok(Some(json!({"config":s.config})))
    }
}

pub fn recordings(state: &Shared) -> CommandResult<Value> {
    let mut s = state.lock().map_err(err)?;
    let rows = session::list(Path::new(s.config["output_root"].as_str().unwrap())).map_err(err)?;
    for row in rows.as_array().unwrap() {
        if let Some(path) = row["directory"].as_str()
            && let Ok(p) = Path::new(path).canonicalize()
        {
            s.sessions.insert(p);
        }
    }
    Ok(rows)
}

pub fn input_enable(enabled: bool, app: &AppCore) -> CommandResult<Value> {
    let state = app.state();
    if !enabled {
        return disable_input(state);
    }
    let mut s = state.lock().map_err(err)?;

    ensure_configurable(&s).map_err(err)?;
    // An ended engine's monitor holds its old mute signal.
    s.monitor.lock().map_err(err)?.take();
    s.engine.take();
    let mut cfg = s.config.clone();
    #[allow(unused_mut)]
    let mut input_device = json!({"endpoint_id":cfg["endpoint_id"],"method":"manual"});
    if let Some(f) = s.fixture.as_object() {
        cfg.as_object_mut().unwrap().extend(f.clone());
    } else if cfg["input_mode"] == "vrchat" {
        #[cfg(windows)]
        {
            input_device = vsm_live::wasapi::vrchat_microphone().map_err(|error| {
                format!("VRChatのマイクを確認できません。手動で選んでください：{error:#}")
            })?;
            cfg["endpoint_id"] = input_device["endpoint_id"].clone();
        }
        #[cfg(all(target_os = "linux", feature = "linux-native"))]
        {
            input_device = vsm_live::pipewire::vrchat_microphone().map_err(|error| {
                format!("VRChatのマイクを確認できません。手動で選んでください：{error:#}")
            })?;
            cfg["endpoint_id"] = input_device["endpoint_id"].clone();
        }
        #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
        {
            return Err("このOSではVRChatのマイク自動選択は未対応です".into());
        }
    } else if cfg["endpoint_id"] == "" {
        return Err("マイクを選んでください".into());
    }
    cfg["input_device"] = input_device.clone();
    let output = s.monitor.clone();
    let video_output = s.video.audio_output();
    s.engine = Some(
        Engine::start(
            cfg,
            Arc::new(move |samples, at| {
                video_output(samples, at);
                if let Some(m) = output.lock().unwrap().as_ref() {
                    m.push(samples, at)?;
                }
                Ok(())
            }),
        )
        .map_err(err)?,
    );
    s.input_device = input_device;
    let rows = s.obs.on_engine_started();
    if let Some(engine) = &s.engine {
        for row in rows {
            engine.command(row).map_err(err)?;
        }
    }

    Ok(json!({"enabled":true}))
}

// Keep the engine delivering the delayed microphone tail while saving, without
// holding Studio or blocking the main event loop. A second start/configure
// cannot race with the old capture device's release.
fn disable_input(state: &Shared) -> CommandResult<Value> {
    let (wait_saved, engine, monitor) = {
        let mut s = state.lock().map_err(err)?;
        if s.input_stopping {
            return Err("入力の停止が完了するまでお待ちください".into());
        }
        s.spout
            .sample(vsm_live::clock::now_ns(), false, None, false, false);
        s.stop_video(vsm_live::clock::now_ns()).map_err(err)?;
        s.input_stopping = true;
        let wait_saved = s.video.save_waiter();
        let engine = s.engine.take();
        let monitor = s.monitor.lock().map_err(err)?.take();
        s.obs.on_engine_stopped();
        (wait_saved, engine, monitor)
    };
    wait_saved();
    drop(engine);
    drop(monitor);
    state.lock().map_err(err)?.input_stopping = false;
    Ok(json!({"enabled":false}))
}

pub fn record_control(recording: bool, app: &AppCore) -> CommandResult<()> {
    let state = app.state();
    let mut s = state.lock().map_err(err)?;
    let at = vsm_live::clock::now_ns();
    if !recording {
        s.spout.manual_stop();
        if s.video.recording() {
            return s.stop_video(at).map_err(err);
        }
    }
    if s.obs_connected() {
        return Err("OBS連携中は、OBSの録画開始・停止に合わせて保存します".into());
    }
    if recording && s.video.enabled() && s.obs_settings["enabled"] == true {
        return Err("単体で動画を録るときは、OBS連携をOFFにしてください".into());
    }
    if !s.running() {
        return Err("先に入力を有効にしてください".into());
    }
    if recording && s.video.enabled() {
        if s.engine.as_ref().unwrap().status()["recording"] == true {
            return Ok(());
        }
        return s.begin_video("studio").map_err(err);
    }
    s.engine.as_ref().unwrap().command(json!({"event":if recording{"recording_started"}else{"recording_stopped"},"source":"studio","qpc_ns":at})).map_err(err)
}

pub fn video_sources(app: &AppCore) -> CommandResult<Value> {
    let sources = vsm_video::list_senders().map_err(err)?;
    app.state().lock().map_err(err)?.video.retry_preview();
    Ok(json!({"sources":sources,"synthetic_allowed":true}))
}

pub fn video_configure(value: Value, app: &AppCore) -> CommandResult<Value> {
    let mut s = app.state().lock().map_err(err)?;
    check_video_settings(&s, value["follow_spout_recording"] == true)?;
    apply_video_settings(&mut s, &value)?;
    let mut out = s.video.status();
    out["spout_recording"] = s.spout_status();
    Ok(out)
}

fn set_video_setting(setting: VideoSetting, app: &AppCore) -> CommandResult<()> {
    let mut s = app.state().lock().map_err(err)?;
    check_video_settings(
        &s,
        matches!(setting, VideoSetting::FollowSpoutRecording(true)),
    )?;
    let (key, value) = match setting {
        VideoSetting::Enabled(enabled) => ("enabled", json!(enabled)),
        VideoSetting::FollowSpoutRecording(follow) => ("follow_spout_recording", json!(follow)),
        VideoSetting::AudioOffsetMs(offset) => ("audio_offset_ms", json!(offset)),
    };
    let config = s.video.config();
    if config[key] == value {
        return Ok(());
    }
    let mut updated = config.clone();
    updated[key] = value;
    apply_video_settings(&mut s, &updated)
}

fn check_video_settings(s: &Studio, enable_spout_follow: bool) -> CommandResult<()> {
    if s.input_stopping
        || s.engine
            .as_ref()
            .is_some_and(|e| e.status()["gain_locked"] == true)
        || s.video.recording()
        || s.video.finalizing()
    {
        return Err("収録中・保存中は映像設定を変更できません".into());
    }
    if enable_spout_follow && s.obs_settings["enabled"] == true {
        return Err("Spout出力に合わせて録画するときは、OBS連携をOFFにしてください".into());
    }
    Ok(())
}

fn apply_video_settings(s: &mut Studio, value: &Value) -> CommandResult<()> {
    let changed = s.video.follows_spout() != (value["follow_spout_recording"] == true);
    s.video.configure(value).map_err(err)?;
    if changed {
        s.spout
            .sample(vsm_live::clock::now_ns(), false, None, false, false);
    }
    Ok(())
}

pub fn video_preview(app: &AppCore) -> CommandResult<Value> {
    let state = app.state();
    let frame = state.lock().map_err(err)?.video.preview_frame();
    Ok(frame
        .as_ref()
        .and_then(video::thumbnail)
        .unwrap_or(Value::Null))
}

pub fn recording_game_audio(path: String, state: &Shared) -> CommandResult<PathBuf> {
    let root = state.lock().map_err(err)?.authorize(&path).map_err(err)?;
    let audio = session::game_audio_path(&root).map_err(err)?;
    Ok(audio)
}

pub fn recording_video(path: String, state: &Shared) -> CommandResult<PathBuf> {
    let root = state.lock().map_err(err)?.authorize(&path).map_err(err)?;
    let video = session::video_path(&root).map_err(err)?;
    Ok(video)
}

/// Replaces the running link; call with the Studio lock held. Dropping the old
/// link only cancels it, and its sink rechecks the token under this lock.
fn restart_obs_link(app: &AppCore, s: &mut Studio) {
    s.obs_link.take();
    if s.obs_settings["enabled"] != true {
        return;
    }
    let Ok(config) = ObsLinkConfig::from_settings(&s.obs_settings) else {
        return;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let token = cancel.clone();
    let weak = Arc::downgrade(&app.inner.state);
    s.obs_link = ObsLink::start(
        config,
        cancel,
        Arc::new(move |signal| {
            let Some(state) = weak.upgrade() else { return };
            let Ok(mut s) = state.lock() else { return };
            if token.load(Ordering::Relaxed) || s.video.recording() {
                return;
            }
            let running = s.running();
            let rows = s.obs.on_signal(&signal, running);
            if let Some(engine) = &s.engine {
                for row in rows {
                    let _ = engine.command(row);
                }
            }
        }),
    )
    .ok();
}

pub fn obs_link_configure(mut value: Value, app: &AppCore, state: &Shared) -> CommandResult<()> {
    let mut s = state.lock().map_err(err)?;
    if s.video.recording() || s.video.finalizing() {
        return Err("録画・保存が完了してからOBS連携を変更してください".into());
    }
    // An empty password field keeps the stored password.
    if value["password"].as_str().is_none_or(str::is_empty) {
        value["password"] = s.obs_settings["password"].clone();
    }
    let value = obs_link::link_settings(&value).map_err(err)?;
    obs_link::save_link_settings(&s.obs_settings_path, &value).map_err(err)?;
    s.obs_settings = value;
    restart_obs_link(app, &mut s);
    Ok(())
}

pub fn monitor_enable(enabled: bool, endpoint: String, state: &Shared) -> CommandResult<()> {
    let mut s = state.lock().map_err(err)?;
    if s.input_stopping {
        return Err("入力の停止が完了するまでお待ちください".into());
    }
    if enabled && !s.running() {
        return Err("先に入力を有効にしてください".into());
    }
    let monitor = if enabled {
        Some(
            Monitor::new_with_mute(endpoint.clone(), s.engine.as_ref().unwrap().mute_signal())
                .map_err(err)?,
        )
    } else {
        None
    };
    *s.monitor.lock().map_err(err)? = monitor;
    s.config["monitor_endpoint"] = json!(endpoint);
    session::save_settings(&s.settings_path, &s.config).map_err(err)
}

pub fn reprocess_recording(path: String, options: Value, state: &Shared) -> CommandResult<()> {
    let mut s = state.lock().map_err(err)?;
    if s.rendering() {
        return Err("再処理が進行中です".into());
    }
    let path = s.authorize(&path).map_err(err)?;
    s.render.take();
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Mutex::new(
        json!({"active":true,"progress":0.,"message":"原音を確認しています"}),
    ));
    let stop = cancel.clone();
    let status = progress.clone();
    let worker=thread::Builder::new().name("vsm-reprocess".into()).spawn(move||{
    let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||session::reprocess(&path,&options,&stop,|p|{*status.lock().unwrap()=json!({"active":true,"progress":p["processed_frames"].as_f64().unwrap_or(0.)/p["total_frames"].as_f64().unwrap_or(1.).max(1.),"message":"再処理しています"});},true)));
    *status.lock().unwrap()=match result{Ok(Ok(report))=>json!({"active":false,"progress":1.,"message":"再処理が完了しました","report":report}),Ok(Err(e))=>json!({"active":false,"error":e.to_string(),"cancelled":stop.load(Ordering::Relaxed)}),Err(_)=>json!({"active":false,"error":"再処理スレッドが異常終了しました"})};
}).map_err(err)?;
    s.render = Some(Render {
        cancel,
        state: progress,
        worker: Some(worker),
    });
    Ok(())
}

pub fn cancel_reprocess(state: &Shared) -> CommandResult<()> {
    if let Some(r) = &state.lock().map_err(err)?.render {
        r.cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}

pub fn rename_recording(path: String, name: String, state: &Shared) -> CommandResult<Value> {
    let mut s = state.lock().map_err(err)?;
    if s.video.finalizing() {
        return Err("動画の保存が完了してから名前を変更してください".into());
    }
    if s.rendering() {
        return Err("再処理が完了してから名前を変更してください".into());
    }
    let root = s.authorize(&path).map_err(err)?;
    let destination = session::rename(&root, &name).map_err(err)?;
    s.sessions.remove(&root);
    s.sessions.insert(destination.clone());
    session::inspect(&destination).map_err(err)
}

pub fn recording_audio(path: String, original: bool, state: &Shared) -> CommandResult<PathBuf> {
    let root = state.lock().map_err(err)?.authorize(&path).map_err(err)?;
    let audio = session::audio_path(&root, original).map_err(err)?;
    Ok(audio)
}

pub fn reveal_recordings_root(_app: &AppCore, state: &Shared) -> CommandResult<PathBuf> {
    // Use the configured storage root, never a path supplied by the WebView or
    // the selected take. Opening an empty library should work before recording.
    let root = {
        let s = state.lock().map_err(err)?;
        PathBuf::from(
            s.config["output_root"]
                .as_str()
                .ok_or("保存先が未設定です")?,
        )
    };
    std::fs::create_dir_all(&root).map_err(err)?;
    let root = root.canonicalize().map_err(err)?;
    Ok(root)
}

pub fn reveal_recording(path: String, state: &Shared) -> CommandResult<PathBuf> {
    state.lock().map_err(err)?.authorize(&path).map_err(err)
}

pub use video::Bitmap;
pub fn preview_bitmap(frame: &vsm_video::VideoFrame) -> Option<Bitmap> {
    video::bitmap(frame)
}

pub mod playback;

pub fn load_fixture(path: &Path) -> Result<Value> {
    vsm_core::wave::load_json(path)
}
