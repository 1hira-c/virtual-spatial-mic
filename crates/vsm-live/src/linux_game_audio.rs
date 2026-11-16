//! Mix VRChat's PipeWire playback streams without changing their playback routes.
use crate::pipewire::Connection;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub type GameAudioOutput = Arc<dyn Fn(&[f32], i64) -> Result<()> + Send + Sync>;
struct Output {
    callback: GameAudioOutput,
    frames: Arc<AtomicU64>,
    error: Option<anyhow::Error>,
}
unsafe extern "C" fn capture_output(data: *mut c_void, samples: *const f32, frames: u32, at: i64) {
    // PipeWire calls synchronously on the recording worker. The buffer remains
    // borrowed until this callback returns; AudioSink copies before returning.
    let state = unsafe { &mut *data.cast::<Output>() };
    if state.error.is_some() {
        return;
    }
    let samples = unsafe { std::slice::from_raw_parts(samples, frames as usize * 2) };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (state.callback)(samples, at)
    })) {
        Ok(Ok(())) => {
            state.frames.fetch_add(frames as u64, Ordering::Relaxed);
        }
        Ok(Err(error)) => state.error = Some(error),
        Err(_) => state.error = Some(anyhow::anyhow!("Game-audio callback panicked")),
    }
}
pub struct GameAudioCapture {
    cancel: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    frames: Arc<AtomicU64>,
    streams: Arc<AtomicU64>,
    clock_correction: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}
impl GameAudioCapture {
    pub fn start(output: GameAudioOutput) -> Result<Self> {
        Self::start_scoped(output, "")
    }
    /// Limit diagnostics to specially named test streams. Production
    /// capture uses `start`, which includes every VRChat playback stream.
    pub fn start_scoped(output: GameAudioOutput, node_prefix: &str) -> Result<Self> {
        let node_prefix = node_prefix.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let frames = Arc::new(AtomicU64::new(0));
        let streams = Arc::new(AtomicU64::new(0));
        let clock_correction = Arc::new(AtomicU64::new(0));
        let (c, e, f, n, correction) = (
            cancel.clone(),
            error.clone(),
            frames.clone(),
            streams.clone(),
            clock_correction.clone(),
        );
        let (ready, waiting) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("vsm-vrchat-pipewire-audio".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let mut reader = Output {
                        callback: output,
                        frames: f,
                        error: None,
                    };
                    let mut connection = Connection::open_game(&node_prefix)?;
                    unsafe {
                        connection
                            .set_game_output(capture_output, (&mut reader as *mut Output).cast())
                    };
                    let started = Instant::now();
                    let mut initialized = false;
                    while !c.load(Ordering::Acquire) {
                        connection.next()?;
                        if let Some(error) = reader.error.take() {
                            return Err(error);
                        }
                        n.store(connection.game_streams() as u64, Ordering::Relaxed);
                        correction.store(connection.game_clock_correction(), Ordering::Relaxed);
                        if !initialized && connection.game_ready() {
                            initialized = true;
                            let _ = ready.send(Ok(()));
                        }
                        ensure!(
                            initialized || started.elapsed() < Duration::from_secs(3),
                            "録画用のVRChat音声キャプチャーを初期化できませんでした"
                        );
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    let error = error.context("録画用のVRChat音声キャプチャーに失敗しました");
                    *e.lock().unwrap() = Some(format!("{error:#}"));
                    let _ = ready.send(Err(error));
                }
            })?;
        if let Err(error) = waiting.recv().context("Game audio worker exited")? {
            cancel.store(true, Ordering::Release);
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self {
            cancel,
            error,
            frames,
            streams,
            clock_correction,
            worker: Some(worker),
        })
    }
    pub fn failed(&self) -> bool {
        self.error.lock().unwrap().is_some()
    }
    pub fn status(&self) -> Value {
        let streams = self.streams.load(Ordering::Relaxed);
        let error = self.error.lock().unwrap().clone();
        json!({"backend":"pipewire_vrchat_mix","state":if error.is_some(){"failed"}else if streams==0{"waiting"}else{"capturing"},"streams":streams,"max_timestamp_correction_ns":self.clock_correction.load(Ordering::Relaxed),"frames":self.frames.load(Ordering::Relaxed),"error":error})
    }
}
impl Drop for GameAudioCapture {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
