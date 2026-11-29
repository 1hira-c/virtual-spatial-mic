use super::*;
use serde::{Deserialize, Serialize};
use std::sync::{
    RwLock, Weak,
    atomic::{AtomicU64, AtomicUsize},
    mpsc,
};
type Wake = Arc<dyn Fn() + Send + Sync>;
type Wakers = Arc<Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>>;
fn notify(wakers: &Wakers) {
    let callbacks: Vec<_> = {
        let mut list = wakers.lock().unwrap();
        list.retain(|callback| callback.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };
    for callback in callbacks {
        callback();
    }
}

#[derive(Clone, Debug)]
pub struct AppOptions {
    pub settings_path: PathBuf,
    pub recordings_root: PathBuf,
    pub fixture: Value,
}

/// Each clone addresses the same capture/recording owner. OBS callbacks retain
/// only a weak reference; shutting down never depends on a GUI event loop.
#[derive(Clone)]
pub struct AppCore {
    pub(crate) inner: Arc<Inner>,
}
pub(crate) struct Inner {
    pub(crate) state: Arc<Shared>,
    tick: Mutex<Option<JoinHandle<()>>>,
    _owner: std::fs::File,
}
impl AppCore {
    pub fn open(options: AppOptions) -> Result<Self> {
        use fs2::FileExt;
        if let Some(parent) = options
            .settings_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let owner = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(options.settings_path.with_file_name(".vsm-owner.lock"))?;
        owner.try_lock_exclusive().map_err(|_| anyhow::anyhow!("同じ設定フォルダーを使うVSMが既に起動しています。旧版とegui版を比較する場合は、別フォルダーの --settings を指定してください"))?;
        let mut config = session::load_settings(&options.settings_path)?;
        if config["output_root"] == "" {
            config["output_root"] = json!(plain(&options.recordings_root));
        }
        if let Some(root) = options.fixture["output_root"].as_str() {
            config["output_root"] = json!(root);
        }
        let obs_settings_path = options.settings_path.with_file_name("obs-link.json");
        let obs_settings = obs_link::load_link_settings(&obs_settings_path)?;
        let video =
            video::VideoRecording::load(options.settings_path.with_file_name("video.json"))?;
        let output_roots = HashSet::from([PathBuf::from(config["output_root"].as_str().unwrap())]);
        let state = Arc::new(Mutex::new(Studio {
            config,
            settings_path: options.settings_path,
            fixture: options.fixture,
            engine: None,
            input_device: Value::Null,
            input_stopping: false,
            monitor: Arc::new(Mutex::new(None)),
            render: None,
            sessions: HashSet::new(),
            output_roots,
            obs_settings,
            obs_settings_path,
            obs_link: None,
            obs: ObsRecording::default(),
            video,
            spout: spout_recording::SpoutRecording::new(),
            closing: Arc::new(AtomicBool::new(false)),
        }));
        let app = Self {
            inner: Arc::new(Inner {
                state,
                tick: Mutex::new(None),
                _owner: owner,
            }),
        };
        restart_obs_link(
            &app,
            &mut *app
                .state()
                .lock()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?,
        );
        let weak = Arc::downgrade(&app.inner.state);
        *app.inner.tick.lock().unwrap() = Some(
            thread::Builder::new()
                .name("vsm-spout-recording".into())
                .spawn(move || {
                    loop {
                        let Some(state) = weak.upgrade() else { break };
                        if let Ok(mut studio) = state.try_lock() {
                            if studio.closing.load(Ordering::Relaxed) {
                                break;
                            }
                            let present = studio.video.sender_present();
                            let ready = studio.video.ready();
                            studio.reconcile_spout(vsm_live::clock::now_ns(), present, ready);
                        }
                        drop(state);
                        thread::sleep(Duration::from_millis(100));
                    }
                })?,
        );
        thread::Builder::new()
            .name("vsm-hrtf".into())
            .spawn(|| drop(vsm_core::dsp::preload()))?;
        Ok(app)
    }
    pub fn state(&self) -> &Shared {
        &self.inner.state
    }
    pub fn preview_frame(&self) -> Option<vsm_video::VideoFrame> {
        self.try_preview_frame().flatten()
    }
    /// None means Studio is busy; Some(None) is an actual empty preview.
    fn try_preview_frame(&self) -> Option<Option<vsm_video::VideoFrame>> {
        Some(self.state().try_lock().ok()?.video.preview_frame())
    }
    pub fn close(&self) {
        if let Ok(mut studio) = self.state().lock() {
            studio.close();
        }
    }
    fn try_snapshot(&self) -> Option<AppSnapshot> {
        let studio = self.state().try_lock().ok()?;
        let status = super::status_locked(&studio);
        let peaks = studio
            .engine
            .as_ref()
            .map(Engine::audio_levels)
            .unwrap_or([0.; 3]);
        let capabilities = Capabilities::from_status(&status);
        Some(AppSnapshot {
            status,
            peaks,
            capabilities,
            closed: false,
        })
    }
    pub fn execute(&self, command: AppCommand) -> CommandResult<Value> {
        let unit = |result: CommandResult<()>| result.map(|()| Value::Null);
        match command {
            AppCommand::SetInput(enabled) => input_enable(enabled, self),
            AppCommand::SetRecording(recording) => unit(record_control(recording, self)),
            AppCommand::SetGain(gain) => configure_gain(gain, self.state()).map(|v| json!(v)),
            AppCommand::Configure(value) => configure(value, self.state()),
            AppCommand::ConfigureVideo(value) => video_configure(value, self),
            AppCommand::SetVideoSetting(setting) => unit(set_video_setting(setting, self)),
            AppCommand::ConfigureObs(value) => unit(obs_link_configure(value, self, self.state())),
            AppCommand::SetMonitor { enabled, endpoint } => {
                unit(monitor_enable(enabled, endpoint, self.state()))
            }
            AppCommand::Devices => audio_devices(),
            AppCommand::VideoSources => video_sources(self),
            AppCommand::Recordings => recordings(self.state()),
            AppCommand::ChooseFolder { purpose, path } => {
                choose_folder(purpose, path, self.state()).map(|v| v.unwrap_or(Value::Null))
            }
            AppCommand::Rename { path, name } => rename_recording(path, name, self.state()),
            AppCommand::Reprocess { path, options } => {
                unit(reprocess_recording(path, options, self.state()))
            }
            AppCommand::CancelReprocess => unit(cancel_reprocess(self.state())),
            AppCommand::Media { path, kind } => {
                let video = kind == MediaKind::Video;
                let game_audio = if video {
                    let root = self
                        .state()
                        .lock()
                        .map_err(err)?
                        .authorize(&path)
                        .map_err(err)?;
                    if session::inspect(&root).map_err(err)?["has_game_audio"] == true {
                        Some(plain(&session::game_audio_path(&root).map_err(err)?))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let file = match kind {
                    MediaKind::Video => recording_video(path, self.state()),
                    MediaKind::GameAudio => recording_game_audio(path, self.state()),
                    MediaKind::Processed => recording_audio(path, false, self.state()),
                    MediaKind::Original => recording_audio(path, true, self.state()),
                }?;
                Ok(json!({"path":plain(&file),"game_audio":game_audio,"video":video}))
            }
            AppCommand::Reveal(path) => {
                let file = if let Some(path) = path {
                    reveal_recording(path, self.state())?
                } else {
                    reveal_recordings_root(self, self.state())?
                };
                Ok(json!(plain(&file)))
            }
            AppCommand::Shutdown => {
                self.close();
                Ok(Value::Null)
            }
        }
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        if let Ok(mut studio) = self.state.lock() {
            studio.close();
        }
        if let Some(tick) = self.tick.get_mut().ok().and_then(Option::take) {
            let _ = tick.join();
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MediaKind {
    Processed,
    Original,
    Video,
    GameAudio,
}

#[derive(Clone, Debug)]
pub enum AppCommand {
    SetInput(bool),
    SetRecording(bool),
    SetGain(f64),
    Configure(Value),
    ConfigureVideo(Value),
    SetVideoSetting(VideoSetting),
    ConfigureObs(Value),
    SetMonitor { enabled: bool, endpoint: String },
    Devices,
    VideoSources,
    Recordings,
    ChooseFolder { purpose: String, path: PathBuf },
    Rename { path: String, name: String },
    Reprocess { path: String, options: Value },
    CancelReprocess,
    Media { path: String, kind: MediaKind },
    Reveal(Option<String>),
    Shutdown,
}

#[derive(Clone, Copy, Debug)]
pub enum VideoSetting {
    Enabled(bool),
    FollowSpoutRecording(bool),
    AudioOffsetMs(i64),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Capabilities {
    pub input_active: bool,
    pub recording: bool,
    pub saving: bool,
    pub can_configure: bool,
    pub can_change_mode: bool,
    pub can_change_gain: bool,
    pub can_start: bool,
    pub can_stop: bool,
}
impl Capabilities {
    fn from_status(status: &Value) -> Self {
        let engine = &status["engine"];
        let active = engine["active"] == true;
        let recording = engine["recording"] == true || status["video"]["status"]["active"] == true;
        let saving = engine["gain_locked"] == true && !recording
            || status["video"]["status"]["state"] == "finalizing"
            || status["input_stopping"] == true;
        let obs = status["obs_link"]["status"]["state"] == "connected";
        Self {
            input_active: active,
            recording,
            saving,
            can_configure: !active && !saving,
            can_change_mode: !recording && !saving,
            can_change_gain: !recording && !saving,
            can_start: active && !recording && !saving && !obs,
            can_stop: recording && (!obs || status["video"]["status"]["active"] == true),
        }
    }
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct AppSnapshot {
    pub status: Value,
    pub peaks: [f32; 3],
    pub capabilities: Capabilities,
    pub closed: bool,
}
struct Request {
    id: u64,
    command: AppCommand,
    reply: mpsc::Sender<CommandReply>,
}
pub struct PendingCommand {
    pub id: u64,
    receiver: mpsc::Receiver<CommandReply>,
}
impl PendingCommand {
    pub fn try_recv(&self) -> Option<CommandReply> {
        match self.receiver.try_recv() {
            Ok(reply) => Some(reply),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(CommandReply {
                id: self.id,
                result: Err("制御スレッドが終了しました".into()),
            }),
        }
    }
}
pub struct CommandReply {
    pub id: u64,
    pub result: CommandResult<Value>,
}

/// Bounded command queue + read-only snapshots. Reading the UI never waits for
/// capture startup, disk I/O, finalization, or another UI's command completion.
#[derive(Clone)]
pub struct AppClient {
    requests: mpsc::SyncSender<Request>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    frame: Arc<RwLock<Option<vsm_video::VideoFrame>>>,
    next_id: Arc<AtomicU64>,
    wakers: Wakers,
    queued: Arc<AtomicUsize>,
}
impl AppClient {
    pub fn start(core: AppCore) -> Result<Self> {
        let (send, receive) = mpsc::sync_channel::<Request>(64);
        let snapshot = Arc::new(RwLock::new(core.try_snapshot().unwrap_or_default()));
        let frame = Arc::new(RwLock::new(None::<vsm_video::VideoFrame>));
        let done = Arc::new(AtomicBool::new(false));
        let wakers: Wakers = Arc::new(Mutex::new(Vec::new()));
        let queued = Arc::new(AtomicUsize::new(0));
        let sample_wakers = wakers.clone();
        let sample_queued = queued.clone();
        let client_snapshot = snapshot.clone();
        let sampler = core.clone();
        let sample_snapshot = snapshot.clone();
        let sample_frame = frame.clone();
        let sample_done = done.clone();
        let sample_thread = thread::Builder::new()
            .name("vsm-state".into())
            .spawn(move || {
                let mut initial: usize = 20;
                while !sample_done.load(Ordering::Acquire) {
                    let mut changed = initial > 0 || sample_queued.load(Ordering::Relaxed) > 0;
                    initial = initial.saturating_sub(1);
                    if let Some(state) = sampler.try_snapshot() {
                        let mut previous = sample_snapshot.write().unwrap();
                        changed |= previous.status != state.status || previous.peaks != state.peaks;
                        *previous = state;
                    }
                    if let Some(frame) = sampler.try_preview_frame() {
                        let mut previous = sample_frame.write().unwrap();
                        changed |= match (previous.as_ref(), frame.as_ref()) {
                            (Some(a), Some(b)) => !Arc::ptr_eq(&a.bgra, &b.bgra),
                            (None, None) => false,
                            _ => true,
                        };
                        *previous = frame;
                    }
                    if changed {
                        notify(&sample_wakers);
                    }
                    thread::sleep(Duration::from_millis(33));
                }
            })?;
        let command_wakers = wakers.clone();
        let command_queued = queued.clone();
        thread::Builder::new()
            .name("vsm-control".into())
            .spawn(move || {
                while let Ok(request) = receive.recv() {
                    let shutdown = matches!(request.command, AppCommand::Shutdown);
                    let result = core.execute(request.command);
                    if let Some(state) = core.try_snapshot() {
                        *snapshot.write().unwrap() = state;
                    }
                    let _ = request.reply.send(CommandReply {
                        id: request.id,
                        result,
                    });
                    command_queued.fetch_sub(1, Ordering::Relaxed);
                    notify(&command_wakers);
                    if shutdown {
                        break;
                    }
                }
                done.store(true, Ordering::Release);
                let _ = sample_thread.join();
                core.close();
                drop(core);
                snapshot.write().unwrap().closed = true;
                notify(&command_wakers);
            })?;
        Ok(Self {
            requests: send,
            snapshot: client_snapshot,
            frame,
            next_id: Arc::new(AtomicU64::new(1)),
            wakers,
            queued,
        })
    }
    pub fn send(&self, command: AppCommand) -> CommandResult<PendingCommand> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, receiver) = mpsc::channel();
        self.queued.fetch_add(1, Ordering::Relaxed);
        self.requests
            .try_send(Request { id, command, reply })
            .map_err(|e| {
                self.queued.fetch_sub(1, Ordering::Relaxed);
                match e {
                    mpsc::TrySendError::Full(_) => {
                        "操作が混み合っています。少し待って再試行してください".to_string()
                    }
                    mpsc::TrySendError::Disconnected(_) => {
                        "アプリの制御が終了しています".to_string()
                    }
                }
            })?;
        Ok(PendingCommand { id, receiver })
    }
    pub fn snapshot(&self) -> AppSnapshot {
        self.snapshot.read().unwrap().clone()
    }
    pub fn preview_frame(&self) -> Option<vsm_video::VideoFrame> {
        self.frame.read().unwrap().clone()
    }
    /// Keep the returned handle alive for as long as the host wants updates.
    pub fn watch(&self, callback: impl Fn() + Send + Sync + 'static) -> Wake {
        let callback: Wake = Arc::new(callback);
        self.wakers.lock().unwrap().push(Arc::downgrade(&callback));
        callback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};
    fn reply(client: &AppClient, command: AppCommand) -> CommandResult<Value> {
        let pending = client.send(command)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(reply) = pending.try_recv() {
                return reply.result;
            }
            if Instant::now() > deadline {
                return Err("Control reply timed out".into());
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn until(client: &AppClient, predicate: impl Fn(&AppSnapshot) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = client.snapshot();
            if predicate(&state) {
                return;
            }
            assert!(Instant::now() < deadline, "state timed out: {state:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
    fn preview_sampling_keeps_the_last_frame_during_contention_and_clears_on_disable() -> Result<()>
    {
        let root = std::env::temp_dir().join(format!(
            "vsm-preview-sampling-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let core = AppCore::open(AppOptions {
            settings_path: root.join("settings.json"),
            recordings_root: root.join("takes"),
            fixture: Value::Null,
        })?;
        let client = AppClient::start(core.clone())?;
        let result = (|| -> Result<()> {
            reply(&client, AppCommand::ConfigureVideo(json!({"enabled":true,"sender_name":"__vsm_test_pattern","fps":30,"follow_spout_recording":false}))).map_err(anyhow::Error::msg)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while client.preview_frame().is_none() {
                ensure!(Instant::now() < deadline, "Synthetic preview did not start");
                thread::sleep(Duration::from_millis(5));
            }
            let initial_time = client.preview_frame().unwrap().qpc_ns;
            let mut missing_sample = None;
            {
                let _busy = core.state().lock().unwrap();
                for sample in 0..20 {
                    if client.preview_frame().is_none() {
                        missing_sample.get_or_insert(sample);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
            ensure!(
                missing_sample.is_none(),
                "An unavailable Studio sample cleared the live preview at sample {missing_sample:?}"
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while client
                .preview_frame()
                .is_none_or(|frame| frame.qpc_ns <= initial_time)
            {
                ensure!(
                    Instant::now() < deadline,
                    "Preview must resume publishing fresh frames after contention"
                );
                thread::sleep(Duration::from_millis(5));
            }
            reply(&client, AppCommand::ConfigureVideo(json!({"enabled":false,"sender_name":"__vsm_test_pattern","fps":30,"follow_spout_recording":false}))).map_err(anyhow::Error::msg)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while client.preview_frame().is_some() {
                ensure!(
                    Instant::now() < deadline,
                    "An actual video disable must clear the old frame"
                );
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        })();
        let _ = reply(&client, AppCommand::Shutdown);
        until(&client, |state| state.closed);
        drop((client, core));
        std::fs::remove_dir_all(root)?;
        result
    }
    #[test]
    fn two_clients_share_one_take_and_enforce_locks_and_media_authorization() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vsm-app-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let events = root.join("events.jsonl");
        std::fs::write(&events, "")?;
        let options = AppOptions {
            settings_path: root.join("settings.json"),
            recordings_root: root.join("takes"),
            fixture: json!({"fixture":true,"fixture_events_path":events,"seconds":0,"follow_vrchat_mute":false}),
        };
        let core = AppCore::open(options.clone())?;
        assert!(
            AppCore::open(options.clone()).is_err(),
            "Only one owner may open a settings folder"
        );
        let client = AppClient::start(core)?;
        let vr = client.clone();
        assert!(reply(&vr, AppCommand::SetRecording(true)).is_err());
        reply(&client, AppCommand::SetInput(true)).map_err(anyhow::Error::msg)?;
        until(&client, |state| state.capabilities.can_start);
        reply(&client, AppCommand::SetRecording(true)).map_err(anyhow::Error::msg)?;
        reply(&vr, AppCommand::SetRecording(true)).map_err(anyhow::Error::msg)?;
        until(&client, |state| state.capabilities.recording);
        assert!(reply(&vr, AppCommand::SetGain(-12.)).is_err());
        assert!(reply(&vr, AppCommand::ConfigureVideo(json!({"enabled":true}))).is_err());
        assert!(
            reply(
                &vr,
                AppCommand::SetVideoSetting(VideoSetting::Enabled(true))
            )
            .is_err()
        );
        assert!(!client.snapshot().capabilities.can_change_mode);
        thread::sleep(Duration::from_millis(300));
        reply(&vr, AppCommand::SetRecording(false)).map_err(anyhow::Error::msg)?;
        until(&client, |state| {
            !state.capabilities.recording && !state.capabilities.saving
        });
        let rows = reply(&client, AppCommand::Recordings).map_err(anyhow::Error::msg)?;
        assert_eq!(
            rows.as_array().unwrap().len(),
            1,
            "duplicate start must not create a second take"
        );
        let directory = rows[0]["directory"].as_str().unwrap().to_string();
        let media = reply(
            &vr,
            AppCommand::Media {
                path: directory,
                kind: MediaKind::Processed,
            },
        )
        .map_err(anyhow::Error::msg)?;
        assert!(Path::new(media["path"].as_str().unwrap()).is_file());
        assert!(
            reply(
                &vr,
                AppCommand::Media {
                    path: root.to_string_lossy().into(),
                    kind: MediaKind::Original
                }
            )
            .is_err()
        );
        reply(&client, AppCommand::SetInput(false)).map_err(anyhow::Error::msg)?;
        reply(&client, AppCommand::Shutdown).map_err(anyhow::Error::msg)?;
        until(&client, |state| state.closed);
        drop(AppCore::open(options)?);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
