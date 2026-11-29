use crate::video_connection::{AUTO_SOURCE, AutoPreview, SYNTHETIC_SOURCE};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};
use vsm_core::wave;
use vsm_video::{
    AudioRecorder, AudioReport, AudioSink, Recorder, VideoConfig, VideoFrame, VideoReport,
    VideoSource,
};

const DELIVERY_DELAY_NS: i64 = 300_000_000;
const SENDER_ENDED: &str = "Spout映像送信元が終了しました";
pub type VideoOutput = Arc<dyn Fn(&[f32], i64) + Send + Sync>;

fn settings(value: &Value) -> Result<Value> {
    ensure!(value.is_object(), "Invalid video settings");
    let enabled = value
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let follow_spout_recording = match value.get("follow_spout_recording") {
        None => false,
        Some(value) => value
            .as_bool()
            .context("Spout録画連動はON/OFFで指定してください")?,
    };
    let sender = value
        .get("sender_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let fps = value.get("fps").and_then(Value::as_u64).unwrap_or(30);
    let audio_offset_ms = match value.get("audio_offset_ms") {
        None => 0,
        Some(offset) => offset
            .as_i64()
            .context("録画音声のタイミング調整は整数のミリ秒で指定してください")?,
    };
    ensure!(
        (-2000..=2000).contains(&audio_offset_ms),
        "録画音声のタイミング調整は-2000〜2000 msで指定してください"
    );
    ensure!(
        sender.len() <= 255 && !sender.contains('\0'),
        "映像入力の名前が不正です"
    );
    ensure!(fps == 30, "初版の録画は30 fpsです");
    // Preserve only the developer fixture. Product sources are always VRChat.
    let sender = if sender == SYNTHETIC_SOURCE {
        SYNTHETIC_SOURCE
    } else {
        AUTO_SOURCE
    };
    Ok(
        json!({"enabled":enabled,"sender_name":sender,"fps":fps,"automatic":sender!=SYNTHETIC_SOURCE,"audio_offset_ms":audio_offset_ms,"follow_spout_recording":follow_spout_recording}),
    )
}

struct Active {
    start: i64,
    staging: PathBuf,
    game_staging: Option<PathBuf>,
    directory: PathBuf,
    sender_name: String,
}

pub struct VideoRecording {
    config: Value,
    settings_path: PathBuf,
    recorder: Option<Recorder>,
    game_recorder: Option<AudioRecorder>,
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
    game_capture: Option<vsm_live::game_audio::GameAudioCapture>,
    finalizer: Option<JoinHandle<()>>,
    preview: AutoPreview,
    tap: Arc<Mutex<Option<AudioSink>>>,
    active: Option<Active>,
    last: Arc<Mutex<Value>>,
}

impl VideoRecording {
    pub fn load(settings_path: PathBuf) -> Result<Self> {
        let config = settings(&if settings_path.exists() {
            wave::load_json(&settings_path)?
        } else {
            json!({})
        })?;
        let preview = AutoPreview::new(
            config["enabled"] == true,
            config["sender_name"] == SYNTHETIC_SOURCE,
        )?;
        let out = Self {
            config,
            settings_path,
            recorder: None,
            game_recorder: None,
            #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
            game_capture: None,
            finalizer: None,
            preview,
            tap: Arc::new(Mutex::new(None)),
            active: None,
            last: Arc::new(Mutex::new(
                json!({"active":false,"state":"idle","error":""}),
            )),
        };
        Ok(out)
    }
    pub fn wait_saved(&mut self) {
        if let Some(worker) = self.finalizer.take() {
            let _ = worker.join();
        }
    }
    /// Keep input alive for the microphone tail without retaining the Studio
    /// mutex. The callback owns only the save status, never this recorder.
    pub fn save_waiter(&self) -> impl FnOnce() + Send + use<> {
        let last = self.last.clone();
        move || loop {
            let pending = last.lock().unwrap()["state"] == "finalizing";
            if !pending {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    pub fn enabled(&self) -> bool {
        self.config["enabled"] == true
    }
    pub fn config(&self) -> &Value {
        &self.config
    }
    pub fn follows_spout(&self) -> bool {
        self.config["follow_spout_recording"] == true
    }
    pub fn ready(&self) -> bool {
        self.preview.status()["active"] == true
    }
    pub fn sender_present(&self) -> Option<bool> {
        let name = self
            .active
            .as_ref()
            .map(|a| a.sender_name.clone())
            .unwrap_or_else(|| {
                self.preview.status()["sender_name"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            });
        self.preview.sender_present(&name)
    }
    pub fn sender_ended(&self) -> bool {
        self.recorder
            .as_ref()
            .is_some_and(|r| r.status().error.as_deref() == Some(SENDER_ENDED))
    }
    pub fn recording(&self) -> bool {
        self.recorder.is_some()
    }
    pub fn finalizing(&self) -> bool {
        self.finalizer
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }
    /// This reserves and initiates stop, so the caller can send the exact same
    /// boundary to the WAV engine. It is not a read-only status accessor.
    pub fn cutoff(&self, requested: i64) -> i64 {
        self.recorder
            .as_ref()
            .map(|recorder| recorder.request_stop_at(requested))
            .unwrap_or(requested)
    }
    pub fn failed(&self) -> bool {
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
        if self
            .game_capture
            .as_ref()
            .is_some_and(|capture| capture.failed())
        {
            return true;
        }
        if self.game_recorder.as_ref().is_some_and(|r| {
            let status = r.status();
            status.error.is_some() || (status.origin_qpc_ns > 0 && !status.active)
        }) {
            return true;
        }
        self.recorder.as_ref().is_some_and(|r| {
            let s = r.status();
            !s.active || s.error.is_some()
        })
    }
    fn source(&self) -> Result<VideoSource> {
        Ok(if self.config["sender_name"] == SYNTHETIC_SOURCE {
            VideoSource::Synthetic {
                width: 1280,
                height: 720,
            }
        } else {
            let connection = self.preview.status();
            ensure!(
                connection["active"] == true,
                "VRChatのカメラでSpoutをONにして、映像の接続を待ってください"
            );
            let name = connection["sender_name"]
                .as_str()
                .context("VRChat映像の接続先が不明です")?;
            VideoSource::Spout {
                sender_name: name.into(),
            }
        })
    }
    fn open_preview(&mut self) {
        self.preview.suspend(false);
    }
    pub fn configure(&mut self, value: &Value) -> Result<()> {
        ensure!(
            !self.recording() && !self.finalizing(),
            "録画・保存が完了してから映像設定を変更してください"
        );
        let normalized = settings(value)?;
        let parent = self
            .settings_path
            .parent()
            .context("映像設定の保存先がありません")?;
        fs::create_dir_all(parent)?;
        wave::save_json(&self.settings_path, &normalized)?;
        self.config = normalized;
        *self.last.lock().unwrap() = json!({"active":false,"state":"idle","error":""});
        self.preview.configure(
            self.enabled(),
            self.config["sender_name"] == SYNTHETIC_SOURCE,
        );
        Ok(())
    }
    pub fn retry_preview(&mut self) {
        // Kept for the legacy enumeration command. Background discovery now
        // retries automatically, including Spout being enabled after startup.
    }
    pub fn recording_name(&self) -> String {
        self.active
            .as_ref()
            .map(|a| {
                a.directory
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_default()
    }
    pub fn audio_output(&self) -> VideoOutput {
        let tap = self.tap.clone();
        Arc::new(move |samples, scheduled| {
            let sink = tap.lock().unwrap().clone();
            if let Some(sink) = sink {
                // The MP4 aligns capture times. Monitor scheduling stays delayed.
                // A video failure must not interrupt audio capture or its archive.
                let _ = sink.push(samples, scheduled - DELIVERY_DELAY_NS);
            }
        })
    }
    pub fn begin(&mut self, root: &Path) -> Result<i64> {
        ensure!(!self.recording() && !self.finalizing(), "録画・保存中です");
        if let Some(worker) = self.finalizer.take() {
            let _ = worker.join();
        }
        let source = self.source()?;
        let sender_name = match &source {
            VideoSource::Spout { sender_name } => sender_name.clone(),
            VideoSource::Synthetic { .. } => SYNTHETIC_SOURCE.into(),
        };
        fs::create_dir_all(root)?;
        ensure!(
            fs2::available_space(root)? >= 1024 * 1024 * 1024,
            "保存開始には1 GiB以上の空き容量が必要です"
        );
        let requested = vsm_live::clock::now_ns();
        let staging = root.join(format!(".vsm-video-{}-{requested}.mp4", std::process::id()));
        let game_staging = if matches!(source, VideoSource::Spout { .. }) {
            Some(root.join(format!(".vsm-game-{}-{requested}.m4a", std::process::id())))
        } else {
            None
        };
        let game_recorder = game_staging
            .as_ref()
            .map(|path| AudioRecorder::prepare(path))
            .transpose()?;
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
        let game_capture = if let Some(game) = &game_recorder {
            let sink = game.audio_sink();
            Some(vsm_live::game_audio::GameAudioCapture::start(Arc::new(
                move |samples, at| sink.push(samples, at),
            ))?)
        } else {
            None
        };
        self.preview.suspend(true);
        let recorder = match Recorder::start(
            &staging,
            VideoConfig {
                source,
                fps: 30,
                bitrate: 8_000_000,
                start_qpc_ns: 0,
                audio_offset_ns: self.config["audio_offset_ms"].as_i64().unwrap_or(0) * 1_000_000,
            },
        ) {
            Ok(recorder) => recorder,
            Err(error) => {
                *self.last.lock().unwrap() =
                    json!({"active":false,"state":"failed","error":format!("{error:#}")});
                self.open_preview();
                return Err(error);
            }
        };
        let at = recorder.status().origin_qpc_ns;
        if let Some(game) = &game_recorder
            && let Err(error) = game.begin_at(at)
        {
            *self.last.lock().unwrap() =
                json!({"active":false,"state":"failed","error":format!("{error:#}")});
            self.open_preview();
            return Err(error);
        }
        let started = chrono::Local::now()
            - chrono::Duration::nanoseconds(vsm_live::clock::now_ns().saturating_sub(at));
        let directory = root.join(started.format("%Y%m%d-%H%M%S").to_string());
        if directory.exists() {
            drop(recorder);
            self.open_preview();
            anyhow::bail!("同じ開始日時の収録が存在します。1秒以上あけて開始してください");
        }
        *self.tap.lock().unwrap() = Some(recorder.audio_sink());
        self.active = Some(Active {
            start: at,
            staging,
            game_staging,
            directory,
            sender_name,
        });
        self.recorder = Some(recorder);
        self.game_recorder = game_recorder;
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
        {
            self.game_capture = game_capture;
        }
        Ok(at)
    }
    pub fn finish(&mut self, cutoff: i64) -> Result<()> {
        self.finish_with_reason(cutoff, "standalone_video_stopped")
    }
    pub fn finish_with_reason(&mut self, cutoff: i64, reason: &str) -> Result<()> {
        let Some(mut recorder) = self.recorder.take() else {
            return Ok(());
        };
        let active = self.active.take().context("録画保存先が不明です")?;
        *self.last.lock().unwrap() = json!({"active":false,"state":"finalizing","error":""});
        let cutoff = recorder.request_stop_at(cutoff);
        if let Some(game) = &self.game_recorder {
            game.request_stop_at(cutoff);
        }
        // Keep the microphone tap alive until its delayed tail is drained. Native
        // encoder finalization and capture shutdown can block, so none of those
        // waits may run while the caller holds the desktop Studio mutex.
        let tap = self.tap.clone();
        #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
        let game_capture = self.game_capture.take();
        let game_recorder = self.game_recorder.take();
        let resume_preview = self.preview.resume_after_recording();
        let last = self.last.clone();
        let reason = reason.to_owned();
        let staging = active.staging.clone();
        self.finalizer = match thread::Builder::new().name("vsm-video-save".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Value> {
                let stopped = recorder.stop_at(cutoff);
                *tap.lock().unwrap() = None;
                #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
                let game_capture = game_capture.map(|capture| capture.status());
                #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
                let game_capture: Option<Value> = None;
                let game_stopped = game_recorder.map(|mut game| game.stop_at(cutoff));
                save_recording(&active, stopped, game_stopped, game_capture, &reason)
            })).unwrap_or_else(|_| Err(anyhow::anyhow!("動画の保存処理が異常終了しました")));
            // Also disconnect and resume preview on a failed/panicking save.
            *tap.lock().unwrap() = None;
            resume_preview();
            *last.lock().unwrap() = match result {
                Ok(report) => report,
                Err(error) => json!({"active":false,"state":"failed","error":format!("{error:#}"),"path":active.staging}),
            };
        }) {
            Ok(worker) => Some(worker),
            Err(error) => {
                *self.tap.lock().unwrap() = None;
                self.open_preview();
                let error = anyhow::Error::new(error)
                    .context("動画の保存スレッドを開始できませんでした");
                *self.last.lock().unwrap() = json!({
                    "active":false,"state":"failed","error":format!("{error:#}"),"path":staging
                });
                return Err(error);
            }
        };
        Ok(())
    }
    pub fn status(&self) -> Value {
        let mut out = self.config.clone();
        let connection = self.preview.status();
        out["sender_name"] = self
            .active
            .as_ref()
            .map(|active| json!(active.sender_name))
            .unwrap_or_else(|| connection["sender_name"].clone());
        if self.config["sender_name"] == SYNTHETIC_SOURCE {
            out["sender_name"] = json!(SYNTHETIC_SOURCE);
        }
        out["connection"] = connection.clone();
        out["status"] = if let Some(recorder) = &self.recorder {
            let mut status = serde_json::to_value(recorder.status()).unwrap_or_default();
            status["state"] = json!(if status["active"] == true {
                "recording"
            } else {
                "failed"
            });
            // The OFF detector seals this recording after confirming sender
            // removal. Do not flash a save-failure message during that interval.
            if self.follows_spout() && self.sender_ended() {
                status["active"] = json!(true);
                status["state"] = json!("recording");
                status["error"] = Value::Null;
            }
            status["path"] = self
                .active
                .as_ref()
                .map(|a| json!(a.directory.join("video.mp4")))
                .unwrap_or(Value::Null);
            status
        } else {
            if self.enabled()
                && !["saved", "failed", "finalizing"]
                    .contains(&self.last.lock().unwrap()["state"].as_str().unwrap_or(""))
                && connection["active"] != true
            {
                json!({"active":false,"state":"waiting","error":connection["error"].as_str().unwrap_or("")})
            } else {
                self.last.lock().unwrap().clone()
            }
        };
        out["preview"] = connection;
        out
    }
    /// Clone the latest immutable BGRA frame while briefly holding only its
    /// pointer lock. BMP resizing/encoding happens after the Studio lock drops.
    pub fn preview_frame(&self) -> Option<VideoFrame> {
        self.recorder
            .as_ref()
            .and_then(Recorder::latest_frame)
            .or_else(|| self.preview.frame())
    }
}

impl Drop for VideoRecording {
    fn drop(&mut self) {
        if self.recording() {
            let _ = self.finish(vsm_live::clock::now_ns());
        }
        self.wait_saved();
    }
}

fn save_recording(
    active: &Active,
    stopped: Result<VideoReport>,
    game_stopped: Option<Result<AudioReport>>,
    game_capture: Option<Value>,
    reason: &str,
) -> Result<Value> {
    let mut report = stopped?;
    if reason == "spout_output_off" && report.warning.as_deref() == Some(SENDER_ENDED) {
        report.warning = None;
    }
    let manifest = wave::load_json(&active.directory.join("session.json"))
        .context("音声の保存先を作成できませんでした。動画は一時ファイルに残っています")?;
    ensure!(
        manifest["recording_start_qpc_ns"].as_i64() == Some(active.start),
        "音声と動画の収録開始が一致しません"
    );
    let destination = active.directory.join("video.mp4");
    ensure!(!destination.exists(), "動画の保存先が既に存在します");
    let mut game = None;
    let mut failed_game = None;
    let mut audio_tracks = 1;
    if let Some(game_path) = &active.game_staging {
        let sidecar = active.directory.join("vrchat-audio.m4a");
        let mut retained_sidecar = false;
        let result = (|| -> Result<_> {
            let game = game_stopped.context("VRChat音声の保存結果がありません")??;
            if let Some(capture) = &game_capture {
                ensure!(
                    capture["error"].is_null(),
                    "VRChat音声の取得に失敗しました：{}",
                    capture["error"]
                );
            }
            ensure!(
                game.origin_qpc_ns == active.start && game.end_qpc_ns == report.end_qpc_ns,
                "VRChat音声と動画の収録時刻が一致しません"
            );
            vsm_video::mp4_tracks::publish_complete(game_path, &sidecar)?;
            retained_sidecar = true;
            let mix_error = vsm_video::mp4_tracks::add_audio_tracks_with_mix(
                &active.staging,
                &sidecar,
                &destination,
                game.audio_frames,
            )?;
            Ok((game, mix_error))
        })();
        let warning = match result {
            Ok((saved, mix_error)) => {
                game = Some(saved);
                audio_tracks = if mix_error.is_some() { 2 } else { 3 };
                mix_error.map(|error| format!(
                    "ミックス音声を保存できませんでした。マイクとVRChat音声は個別トラックに保存しました：{error:#}"
                ))
            }
            Err(error) => {
                let error = format!("{error:#}");
                let warning = format!(
                    "VRChat音声を保存できませんでした。映像とマイク音声のみ保存しました：{error}"
                );
                // Keep any acquired game data explicitly marked as failed. A
                // failed partial sidecar is never advertised as a second track.
                let mut detail = json!({"status":"failed", "error":error});
                if retained_sidecar {
                    detail["path"] = json!("vrchat-audio.m4a");
                } else if game_path.exists() {
                    let partial = active.directory.join("vrchat-audio.partial.m4a");
                    if vsm_video::mp4_tracks::publish_complete(game_path, &partial).is_ok() {
                        detail["path"] = json!("vrchat-audio.partial.m4a");
                    } else {
                        detail["staging_path"] = json!(game_path);
                    }
                }
                failed_game = Some(detail);
                vsm_video::mp4_tracks::publish_complete(&active.staging, &destination)?;
                Some(warning)
            }
        };
        if let Some(warning) = warning {
            report.warning = Some(match report.warning.take() {
                Some(previous) => format!("{previous} / {warning}"),
                None => warning,
            });
        }
    } else {
        vsm_video::mp4_tracks::publish_complete(&active.staging, &destination)?;
    }
    let audio_offset_ms = report.audio_offset_ns / 1_000_000;
    let mut metadata = serde_json::to_value(report)?;
    metadata["audio_offset_ms"] = json!(audio_offset_ms);
    metadata["path"] = json!("video.mp4");
    metadata["sender_name"] = json!(active.sender_name);
    metadata["timeline"] = json!("source_capture_qpc");
    metadata["monitor_delivery_delay_removed_ns"] = json!(DELIVERY_DELAY_NS);
    metadata["preroll_included"] = json!(false);
    metadata["audio"] = json!(match audio_tracks {
        3 => "VSM mix (default), VSM microphone and VRChat audio",
        2 => "VSM microphone and VRChat audio in separate tracks",
        _ => "VSM processed microphone only",
    });
    metadata["audio_tracks"] = json!(audio_tracks);
    if let Some(game) = game {
        metadata["game_audio"] = serde_json::to_value(game)?;
        metadata["game_audio"]["path"] = json!("vrchat-audio.m4a");
        metadata["game_audio"]["status"] = json!("saved");
    } else if let Some(failed) = failed_game {
        metadata["game_audio"] = failed;
    }
    if active.game_staging.is_some() {
        metadata["game_audio_capture"] = json!(game_capture);
    }
    metadata["status"] = json!("saved");
    metadata["stop_reason"] = json!(reason);
    wave::save_json(&active.directory.join("video.json"), &metadata)?;
    if audio_tracks > 1 {
        let _ = fs::remove_file(&active.staging);
    }
    Ok(
        json!({"active":false,"state":"saved","error":metadata["warning"].as_str().unwrap_or(""),"path":destination,"frames":metadata["video_frames"],"report":metadata}),
    )
}

pub fn thumbnail(frame: &VideoFrame) -> Option<Value> {
    let image = bitmap(frame)?;
    Some(
        json!({"bmp_base64":STANDARD.encode(image.bytes),"width":image.width,"height":image.height}),
    )
}

pub struct Bitmap {
    pub bytes: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// Binary BMP is also used by the custom preview protocol, avoiding base64 IPC.
pub fn bitmap(frame: &VideoFrame) -> Option<Bitmap> {
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if frame.width == 0 || frame.height == 0 || frame.bgra.len() != expected {
        return None;
    }
    const MAX_EDGE: u32 = 960;
    let edge = frame.width.max(frame.height);
    let dimension = |value: u32| {
        if edge <= MAX_EDGE {
            value as usize
        } else {
            // Round to the nearest pixel, retaining the aspect ratio in both
            // portrait and landscape. Native small frames are never enlarged.
            ((value as u64 * MAX_EDGE as u64 + edge as u64 / 2) / edge as u64).max(1) as usize
        }
    };
    let width = dimension(frame.width);
    let height = dimension(frame.height);
    let stride = (width * 3 + 3) & !3;
    let length = 54 + stride * height;
    let mut bytes = vec![0u8; length];
    bytes[..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&(length as u32).to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes[34..38].copy_from_slice(&((stride * height) as u32).to_le_bytes());
    for y in 0..height {
        for x in 0..width {
            let index = ((y * frame.height as usize / height) * frame.width as usize
                + x * frame.width as usize / width)
                * 4;
            let target = 54 + y * stride + x * 3;
            bytes[target..target + 3].copy_from_slice(&frame.bgra[index..index + 3]);
        }
    }
    Some(Bitmap {
        bytes,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_waiter_releases_the_status_lock_and_finishes_on_success_or_failure() -> Result<()> {
        use std::{
            sync::mpsc,
            time::{Duration, SystemTime, UNIX_EPOCH},
        };

        for completed in ["saved", "failed"] {
            let path = std::env::temp_dir().join(format!(
                "vsm-waiter-{}-{}.json",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            let video = VideoRecording::load(path)?;
            *video.last.lock().unwrap() = json!({"state":"finalizing"});
            let wait = video.save_waiter();
            let (done, receive) = mpsc::channel();
            let worker = thread::spawn(move || {
                wait();
                done.send(()).unwrap();
            });
            assert!(matches!(
                receive.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            // Publishing completion must be possible while the waiter sleeps.
            *video.last.lock().unwrap() = json!({"state":completed});
            receive.recv_timeout(Duration::from_secs(2))?;
            worker.join().unwrap();
            // An already complete save returns without starting another wait.
            video.save_waiter()();
        }
        Ok(())
    }

    #[test]
    fn disabling_input_waits_for_saving_without_holding_studio() -> Result<()> {
        use crate::{Studio, disable_input, ensure_configurable};
        use std::{
            sync::mpsc,
            time::{Duration, SystemTime, UNIX_EPOCH},
        };
        use vsm_live::obs_link::ObsRecording;
        for completed in ["saved", "failed"] {
            let settings = std::env::temp_dir().join(format!(
                "vsm-input-stop-{}-{}.json",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            let video = VideoRecording::load(settings.clone())?;
            let result = video.last.clone();
            *result.lock().unwrap() = json!({"state":"finalizing"});
            let state = Arc::new(Mutex::new(Studio {
                config: vsm_core::session::defaults(),
                settings_path: settings.clone(),
                fixture: Value::Null,
                engine: None,
                input_device: Value::Null,
                input_stopping: false,
                monitor: Arc::new(Mutex::new(None)),
                render: None,
                sessions: Default::default(),
                output_roots: Default::default(),
                obs_settings: json!({"enabled":false}),
                obs_settings_path: settings.with_file_name("unused-obs.json"),
                obs_link: None,
                obs: ObsRecording::default(),
                video,
                spout: Default::default(),
                closing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }));
            let pending = state.clone();
            let (done, receive) = mpsc::channel();
            let worker = thread::spawn(move || done.send(disable_input(&pending)).unwrap());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if state.try_lock().is_ok_and(|s| s.input_stopping) {
                    break;
                }
                ensure!(
                    std::time::Instant::now() < deadline,
                    "input stop kept Studio locked"
                );
                thread::sleep(Duration::from_millis(2));
            }
            {
                let studio = state
                    .try_lock()
                    .expect("save wait must leave Studio available");
                assert!(ensure_configurable(&studio).is_err());
            }
            assert!(
                disable_input(&state).is_err(),
                "a second input stop must not race"
            );
            assert!(matches!(receive.try_recv(), Err(mpsc::TryRecvError::Empty)));
            *result.lock().unwrap() = json!({"state":completed});
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(2))?.unwrap()["enabled"],
                false
            );
            worker.join().unwrap();
            assert!(!state.lock().unwrap().input_stopping);
        }
        Ok(())
    }

    #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
    mod saving {
        use super::*;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct TestRoot(PathBuf);
        impl Drop for TestRoot {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn native_take() -> Result<(TestRoot, Active, VideoReport, AudioReport)> {
            let root = TestRoot(std::env::temp_dir().join(format!(
                "vsm-video-save-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            )));
            fs::create_dir(&root.0)?;
            let staging = root.0.join("primary.mp4");
            let game_staging = root.0.join("game.m4a");
            let mut game = AudioRecorder::prepare(&game_staging)?;
            let mut recorder = Recorder::start(
                &staging,
                VideoConfig {
                    source: VideoSource::Synthetic {
                        width: 128,
                        height: 72,
                    },
                    fps: 30,
                    bitrate: 500_000,
                    start_qpc_ns: 0,
                    audio_offset_ns: 0,
                },
            )?;
            let start = recorder.status().origin_qpc_ns;
            game.begin_at(start)?;
            for first in (0..12_000).step_by(480) {
                let at = start + first * 1_000_000_000 / 48_000;
                while vsm_video::now_ns() < at + 10_000_000 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                recorder.audio_sink().push(&[0.125; 960], at)?;
                game.audio_sink().push(&[-0.0625; 960], at)?;
            }
            let cutoff = start + 250_000_000;
            game.request_stop_at(cutoff);
            let video_report = recorder.stop_at(cutoff)?;
            let game_report = game.stop_at(cutoff)?;
            let directory = root.0.join("take");
            fs::create_dir(&directory)?;
            wave::save_json(
                &directory.join("session.json"),
                &json!({
                    "kind":"native_obs_ring_take", "status":"stopped", "config":{},
                    "recording_start_qpc_ns":start, "recording_stop_qpc_ns":cutoff,
                }),
            )?;
            let active = Active {
                start,
                staging,
                game_staging: Some(game_staging),
                directory,
                sender_name: "VRCSender1".into(),
            };
            Ok((root, active, video_report, game_report))
        }

        #[cfg(windows)]
        #[test]
        fn stopping_returns_while_the_native_encoder_drains_its_delayed_tail() -> Result<()> {
            use std::time::{Duration, Instant};

            let root = TestRoot(std::env::temp_dir().join(format!(
                "vsm-video-stop-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            )));
            fs::create_dir(&root.0)?;
            let mut video = VideoRecording::load(root.0.join("settings.json"))?;
            let staging = root.0.join("primary.mp4");
            let recorder = Recorder::start(
                &staging,
                VideoConfig {
                    source: VideoSource::Synthetic {
                        width: 128,
                        height: 72,
                    },
                    fps: 30,
                    bitrate: 500_000,
                    start_qpc_ns: 0,
                    audio_offset_ns: -2_000_000_000,
                },
            )?;
            let start = recorder.status().origin_qpc_ns;
            let cutoff = start + 100_000_000;
            let directory = root.0.join("take");
            fs::create_dir(&directory)?;
            wave::save_json(
                &directory.join("session.json"),
                &json!({
                    "kind":"native_obs_ring_take", "status":"stopped", "config":{},
                    "recording_start_qpc_ns":start, "recording_stop_qpc_ns":cutoff,
                }),
            )?;
            *video.tap.lock().unwrap() = Some(recorder.audio_sink());
            video.active = Some(Active {
                start,
                staging,
                game_staging: None,
                directory: directory.clone(),
                sender_name: SYNTHETIC_SOURCE.into(),
            });
            video.recorder = Some(recorder);
            let output = video.audio_output();

            let stopped_at = Instant::now();
            video.finish(cutoff)?;
            assert!(stopped_at.elapsed() < Duration::from_secs(1));
            assert!(!video.recording());
            assert!(video.finalizing());
            assert_eq!(video.status()["status"]["state"], "finalizing");
            assert!(video.tap.lock().unwrap().is_some());
            assert!(video.configure(&json!({})).is_err());
            assert!(video.begin(&root.0).is_err());
            // A repeated stop must not change the first cutoff or replace its
            // finalizer. Audio arriving after the stop still reaches that take.
            video.finish(start + 1)?;
            for first in (0..4_800).step_by(480) {
                output(
                    &[0.125; 960],
                    start + 2_000_000_000 + first * 1_000_000_000 / 48_000 + DELIVERY_DELAY_NS,
                );
            }
            let deadline = Instant::now() + Duration::from_secs(15);
            while video.finalizing() {
                ensure!(
                    Instant::now() < deadline,
                    "native video save did not finish"
                );
                // Reading status must remain possible while the worker drains.
                // It can publish "saved" immediately before its thread exits.
                let state = video.status()["status"]["state"].clone();
                assert!(state == "finalizing" || state == "saved");
                std::thread::sleep(Duration::from_millis(10));
            }
            video.wait_saved();
            let saved = video.status();
            assert_eq!(saved["status"]["state"], "saved", "{saved}");
            assert_eq!(saved["status"]["report"]["end_qpc_ns"], cutoff);
            assert_eq!(
                saved["status"]["report"]["audio_offset_ns"],
                -2_000_000_000i64
            );
            assert!(video.tap.lock().unwrap().is_none());
            let decoded = vsm_video::decode_check(&directory.join("video.mp4"))?;
            assert!(decoded.video_frames > 0);
            assert!(
                decoded.audio_nonzero_samples > 0,
                "delayed microphone tail was discarded"
            );
            video.configure(&json!({}))?;
            Ok(())
        }

        #[test]
        fn game_audio_failures_preserve_a_playable_microphone_video() -> Result<()> {
            for failure in ["capture", "aac", "timestamp", "remux"] {
                let (_root, active, video, mut game) = native_take()?;
                let primary = fs::read(&active.staging)?;
                let expected_error = match failure {
                    "capture" => "injected capture failure",
                    "aac" => "injected AAC failure",
                    "timestamp" => {
                        game.end_qpc_ns -= 1;
                        "時刻が一致"
                    }
                    "remux" => {
                        // Publishing the sidecar succeeds, then the MP4 parser
                        // rejects it during remux; no product hook is needed.
                        fs::write(active.game_staging.as_ref().unwrap(), b"invalid game AAC")?;
                        "Invalid MP4"
                    }
                    _ => unreachable!(),
                };
                let game_bytes = fs::read(active.game_staging.as_ref().unwrap())?;
                let capture = if failure == "capture" {
                    json!({"state":"failed", "error":"injected capture failure"})
                } else {
                    json!({"state":"stopped", "error":null})
                };
                let game_result = if failure == "aac" {
                    Err(anyhow::anyhow!("injected AAC failure"))
                } else {
                    Ok(game)
                };
                let saved = save_recording(
                    &active,
                    Ok(video),
                    Some(game_result),
                    Some(capture.clone()),
                    "standalone_video_failed",
                )?;
                assert_eq!(saved["state"], "saved");
                assert!(saved["error"].as_str().unwrap().contains(expected_error));
                let metadata = wave::load_json(&active.directory.join("video.json"))?;
                assert_eq!(metadata["audio_tracks"], 1);
                assert_eq!(metadata["game_audio"]["status"], "failed");
                assert!(
                    metadata["game_audio"]["error"]
                        .as_str()
                        .unwrap()
                        .contains(expected_error)
                );
                assert_eq!(metadata["game_audio_capture"], capture);
                let retained = if failure == "remux" {
                    "vrchat-audio.m4a"
                } else {
                    "vrchat-audio.partial.m4a"
                };
                assert_eq!(metadata["game_audio"]["path"], retained);
                assert_eq!(fs::read(active.directory.join(retained))?, game_bytes);
                assert!(!active.game_staging.as_ref().unwrap().exists());
                let path = vsm_core::session::video_path(&active.directory)?;
                assert_eq!(fs::read(&path)?, primary);
                assert_eq!(
                    vsm_core::session::inspect(&active.directory)?["has_game_audio"],
                    false
                );
                check_video_and_microphone(&path)?;
            }
            Ok(())
        }

        #[test]
        fn normal_game_audio_save_adds_the_mix_and_keeps_the_sidecar() -> Result<()> {
            let (_root, active, video, game) = native_take()?;
            let sidecar = fs::read(active.game_staging.as_ref().unwrap())?;
            let saved = save_recording(
                &active,
                Ok(video),
                Some(Ok(game)),
                Some(json!({"state":"stopped", "error":null})),
                "spout_output_off",
            )?;
            assert_eq!(saved["state"], "saved");
            assert_eq!(saved["report"]["audio_tracks"], 3);
            assert_eq!(saved["report"]["warning"], Value::Null);
            assert_eq!(saved["report"]["game_audio"]["status"], "saved");
            assert_eq!(
                fs::read(active.directory.join("vrchat-audio.m4a"))?,
                sidecar
            );
            assert_eq!(
                vsm_core::session::inspect(&active.directory)?["has_game_audio"],
                true
            );
            check_video_and_microphone(&vsm_core::session::video_path(&active.directory)?)?;
            assert!(!active.staging.exists());
            Ok(())
        }

        #[test]
        fn mix_failure_keeps_both_independent_tracks_playable() -> Result<()> {
            let (_root, active, video, mut game) = native_take()?;
            game.audio_frames = 0;
            let saved = save_recording(&active, Ok(video), Some(Ok(game)), None, "studio")?;
            assert_eq!(saved["state"], "saved");
            assert_eq!(saved["report"]["audio_tracks"], 2);
            assert!(saved["error"].as_str().unwrap().contains("ミックス音声"));
            assert!(vsm_core::session::game_audio_path(&active.directory)?.is_file());
            check_video_and_microphone(&active.directory.join("video.mp4"))?;
            Ok(())
        }

        fn check_video_and_microphone(path: &Path) -> Result<()> {
            use vsm_video::decode::{DecodedFrame, Decoder};

            assert!(matches!(
                Decoder::open(path, false)?.next_frame()?,
                Some(DecodedFrame::Video { .. })
            ));
            let mut decoder = Decoder::open(path, true)?;
            while let Some(DecodedFrame::Audio { samples, .. }) = decoder.next_frame()? {
                if samples.iter().any(|sample| *sample > 0.08) {
                    return Ok(());
                }
            }
            anyhow::bail!("No non-silent microphone audio in the saved video");
        }

        #[test]
        fn saving_never_replaces_an_existing_video_or_sidecar() -> Result<()> {
            for existing in ["video.mp4", "vrchat-audio.m4a"] {
                let (_root, active, video, game) = native_take()?;
                let primary = fs::read(&active.staging)?;
                let game_bytes = fs::read(active.game_staging.as_ref().unwrap())?;
                fs::write(active.directory.join(existing), b"existing user data")?;
                let _ = save_recording(&active, Ok(video), Some(Ok(game)), None, "studio");
                assert_eq!(
                    fs::read(active.directory.join(existing))?,
                    b"existing user data"
                );
                if active.staging.exists() {
                    assert_eq!(fs::read(&active.staging)?, primary);
                } else {
                    assert_eq!(fs::read(active.directory.join("video.mp4"))?, primary);
                }
                let retained_game = if active.game_staging.as_ref().unwrap().exists() {
                    active.game_staging.as_ref().unwrap().clone()
                } else {
                    active.directory.join("vrchat-audio.partial.m4a")
                };
                assert_eq!(fs::read(retained_game)?, game_bytes);
            }
            Ok(())
        }
    }

    #[test]
    fn product_video_settings_are_always_vrchat_while_fixture_is_preserved() {
        for sender in ["", "OBS", "VRCSender1", "__vsm_vrchat_auto"] {
            let value = settings(&json!({"enabled":true,"sender_name":sender,"fps":30})).unwrap();
            assert_eq!(value["sender_name"], AUTO_SOURCE);
            assert_eq!(value["automatic"], true);
        }
        let value = settings(&json!({"sender_name":SYNTHETIC_SOURCE})).unwrap();
        assert_eq!(value["sender_name"], SYNTHETIC_SOURCE);
        assert_eq!(value["automatic"], false);
    }

    #[test]
    fn spout_follow_is_opt_in_and_requires_a_boolean() {
        assert_eq!(
            settings(&json!({})).unwrap()["follow_spout_recording"],
            false
        );
        for enabled in [false, true] {
            let value = settings(&json!({"follow_spout_recording":enabled})).unwrap();
            assert_eq!(value["follow_spout_recording"], enabled);
            assert_eq!(settings(&value).unwrap(), value);
        }
        for invalid in [json!(null), json!(1), json!("true"), json!([])] {
            assert!(settings(&json!({"follow_spout_recording":invalid})).is_err());
        }
    }

    #[test]
    fn legacy_video_settings_default_audio_offset_to_zero() {
        for old in [
            json!({}),
            json!({"enabled":true,"sender_name":"VRCSender1","fps":30}),
            json!({"enabled":false,"sender_name":SYNTHETIC_SOURCE}),
        ] {
            assert_eq!(settings(&old).unwrap()["audio_offset_ms"], 0);
        }
    }

    #[test]
    fn audio_offset_accepts_integer_bounds_and_survives_source_normalization() {
        for offset in [-2000, -1, 0, 1, 2000] {
            for sender in ["VRCSender1", "OBS", AUTO_SOURCE, SYNTHETIC_SOURCE] {
                let normalized = settings(&json!({
                    "enabled":true,"sender_name":sender,"fps":30,"audio_offset_ms":offset,
                }))
                .unwrap();
                assert_eq!(normalized["audio_offset_ms"].as_i64(), Some(offset));
                assert_eq!(normalized["enabled"], true);
                assert_eq!(normalized["fps"], 30);
                assert_eq!(
                    normalized["sender_name"],
                    if sender == SYNTHETIC_SOURCE {
                        SYNTHETIC_SOURCE
                    } else {
                        AUTO_SOURCE
                    }
                );
                assert_eq!(settings(&normalized).unwrap(), normalized);
            }
        }
    }

    #[test]
    fn audio_offset_rejects_invalid_types_fractional_numbers_and_range() {
        for invalid in [
            json!(-2001),
            json!(2001),
            json!(i64::MIN),
            json!(i64::MAX),
            json!(u64::MAX),
            json!(-0.5),
            json!(0.5),
            json!(1.0),
            json!("100"),
            json!(null),
            json!(true),
            json!([]),
            json!({}),
        ] {
            assert!(settings(&json!({"audio_offset_ms":invalid})).is_err());
        }
    }
    #[test]
    fn thumbnail_preserves_top_down_channels_and_scanline_padding() {
        let frame = VideoFrame {
            width: 2,
            height: 2,
            qpc_ns: 0,
            bgra: Arc::new(vec![
                1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255,
            ]),
        };
        let image = thumbnail(&frame).unwrap();
        let bytes = STANDARD
            .decode(image["bmp_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(&bytes[..2], b"BM");
        assert_eq!(&bytes[54..62], &[1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(&bytes[62..70], &[7, 8, 9, 10, 11, 12, 0, 0]);
        assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()), -2);
    }

    fn solid_frame(width: u32, height: u32) -> VideoFrame {
        VideoFrame {
            width,
            height,
            qpc_ns: 0,
            bgra: Arc::new([23, 47, 91, 255].repeat(width as usize * height as usize)),
        }
    }

    #[test]
    fn thumbnail_caps_long_edge_without_upscaling_or_distorting_orientation() {
        for (width, height, expected_width, expected_height) in [
            (1920, 1080, 960, 540),
            (1080, 1920, 540, 960),
            (3840, 2160, 960, 540),
            (640, 360, 640, 360),
            (360, 640, 360, 640),
            (960, 960, 960, 960),
            (1001, 563, 960, 540),
        ] {
            let frame = solid_frame(width, height);
            let shared = frame.bgra.clone();
            let image = thumbnail(&frame).unwrap();
            assert_eq!(image["width"], expected_width);
            assert_eq!(image["height"], expected_height);
            assert!(Arc::ptr_eq(&frame.bgra, &shared));
            let bytes = STANDARD
                .decode(image["bmp_base64"].as_str().unwrap())
                .unwrap();
            let stride = (expected_width as usize * 3 + 3) & !3;
            assert_eq!(bytes.len(), 54 + stride * expected_height as usize);
            assert_eq!(
                u32::from_le_bytes(bytes[2..6].try_into().unwrap()) as usize,
                bytes.len()
            );
            assert_eq!(
                i32::from_le_bytes(bytes[18..22].try_into().unwrap()),
                expected_width
            );
            assert_eq!(
                i32::from_le_bytes(bytes[22..26].try_into().unwrap()),
                -expected_height
            );
            assert_eq!(&bytes[54..57], &[23, 47, 91]);
            let last =
                54 + (expected_height as usize - 1) * stride + (expected_width as usize - 1) * 3;
            assert_eq!(&bytes[last..last + 3], &[23, 47, 91]);
        }
    }

    #[test]
    fn thumbnail_samples_scaled_coordinates_and_rejects_invalid_frames() {
        let mut frame = solid_frame(1920, 2);
        let pixels = Arc::make_mut(&mut frame.bgra);
        pixels[0..4].copy_from_slice(&[1, 2, 3, 255]);
        pixels[1918 * 4..1918 * 4 + 4].copy_from_slice(&[4, 5, 6, 255]);
        let image = thumbnail(&frame).unwrap();
        assert_eq!(image["width"], 960);
        assert_eq!(image["height"], 1);
        let bytes = STANDARD
            .decode(image["bmp_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(&bytes[54..57], &[1, 2, 3]);
        assert_eq!(&bytes[54 + 959 * 3..54 + 960 * 3], &[4, 5, 6]);
        for (width, height, pixels) in [
            (0, 3, vec![]),
            (2, 2, vec![0; 15]),
            (u32::MAX, u32::MAX, vec![]),
        ] {
            assert!(
                thumbnail(&VideoFrame {
                    width,
                    height,
                    qpc_ns: 0,
                    bgra: Arc::new(pixels)
                })
                .is_none()
            );
        }
    }

    #[test]
    #[ignore = "Developer performance diagnostic; timings are not a correctness threshold"]
    fn thumbnail_960_preview_cost() {
        let frame = solid_frame(1920, 1080);
        let before = std::time::Instant::now();
        let mut bytes = 0;
        for _ in 0..80 {
            let image = std::hint::black_box(thumbnail(std::hint::black_box(&frame)).unwrap());
            bytes = image["bmp_base64"].as_str().unwrap().len();
        }
        let elapsed = before.elapsed();
        eprintln!(
            "960×540 thumbnail+base64: {:?}/frame, {} encoded bytes/frame, {} encoded bytes/second at 4 fps",
            elapsed / 80,
            bytes,
            bytes * 4
        );
    }
}
