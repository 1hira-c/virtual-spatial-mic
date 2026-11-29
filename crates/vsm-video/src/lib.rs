//! Spout reception and H.264/AAC MP4 recording.
//!
//! Windows uses D3D11/Media Foundation. Linux's `linux-native` feature receives
//! Spout2PW PipeWire streams and uses isolated LGPL FFmpeg libraries. Input audio
//! uses the capture clock, not the delayed monitor presentation clock. Legacy
//! `qpc_ns` fields contain CLOCK_MONOTONIC nanoseconds on Linux.

use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

#[cfg(all(target_os = "linux", feature = "linux-native"))]
mod linux;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
pub use platform::{DecodeReport, decode_check, inspect};
mod flow;
pub mod mp4_tracks;
mod pixels;
use flow::AudioQueue;
#[cfg(windows)]
pub mod spout;

#[derive(Clone, Debug)]
pub enum VideoSource {
    Spout { sender_name: String },
    Synthetic { width: u32, height: u32 },
}

#[derive(Clone, Debug)]
pub struct VideoConfig {
    pub source: VideoSource,
    pub fps: u32,
    pub bitrate: u32,
    /// Zero chooses the QPC clock immediately after encoder initialization.
    /// A positive clock is useful for deterministic developer fixtures.
    pub start_qpc_ns: i64,
    /// Manual MP4-only audio alignment. Positive delays audio, negative advances
    /// it. The capture/source clock remains unchanged for WAV and monitoring.
    pub audio_offset_ns: i64,
}
impl VideoConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (-2_000_000_000..=2_000_000_000).contains(&self.audio_offset_ns),
            "Video audio offset must be between -2000 and +2000 ms"
        );
        ensure!(
            (1..=60).contains(&self.fps),
            "Video frame rate must be 1–60 fps"
        );
        ensure!(
            (100_000..=80_000_000).contains(&self.bitrate),
            "Video bitrate outside supported bounds"
        );
        if let VideoSource::Synthetic { width, height } = self.source {
            ensure!(
                (16..=4096).contains(&width)
                    && (16..=4096).contains(&height)
                    && width % 2 == 0
                    && height % 2 == 0,
                "Video dimensions must be even and 16–4096"
            );
        }
        Ok(())
    }
}

/// The encoder actually selected for this recording, rather than a request
/// to allow hardware transforms. Adapter identifiers are diagnostic metadata.
#[derive(Clone, Debug, Serialize)]
pub struct VideoEncoderInfo {
    pub backend: &'static str,
    pub name: String,
    pub adapter: Option<String>,
    pub adapter_luid: Option<String>,
    pub fallback_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct VideoStatus {
    pub encoder: Option<VideoEncoderInfo>,
    pub active: bool,
    pub origin_qpc_ns: i64,
    pub end_qpc_ns: Option<i64>,
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    pub audio_frames: u64,
    pub repeated_frames: u64,
    pub skipped_frames: u64,
    pub queued_audio_frames: u64,
    pub peak_audio_queue_frames: u64,
    pub audio_queue_rejected_frames: u64,
    pub max_video_processing_ns: u64,
    pub max_audio_jitter_frames: f64,
    pub audio_clock_adjustment_frames: i64,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct VideoReport {
    pub encoder: Option<VideoEncoderInfo>,
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_frames: u64,
    pub audio_frames: u64,
    pub repeated_frames: u64,
    pub skipped_frames: u64,
    pub peak_audio_queue_frames: u64,
    pub max_video_processing_ns: u64,
    pub max_audio_jitter_frames: f64,
    pub audio_clock_adjustment_frames: i64,
    pub origin_qpc_ns: i64,
    pub end_qpc_ns: i64,
    pub audio_timestamp_basis: &'static str,
    pub audio_offset_ns: i64,
    pub video_timestamp_basis: &'static str,
    pub first_video_acquired_qpc_ns: i64,
    pub last_video_acquired_qpc_ns: i64,
    pub video_codec: &'static str,
    pub audio_codec: &'static str,
    pub warning: Option<String>,
}

#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// Receiver-side acquisition QPC, before CPU readback. This is not the
    /// VRChat renderer's source timestamp, which this transport does not expose.
    pub qpc_ns: i64,
    /// Top-down BGRA, tightly packed, alpha is always 255.
    pub bgra: Arc<Vec<u8>>,
}
type Latest = Arc<Mutex<Option<VideoFrame>>>;

#[derive(Clone)]
pub struct AudioSink {
    queue: Arc<AudioQueue>,
    status: Arc<Mutex<VideoStatus>>,
}
impl AudioSink {
    /// Stereo interleaved 48 kHz float audio and QPC capture timestamp.
    /// This call never blocks the real-time audio engine.
    pub fn push(&self, samples: &[f32], source_qpc_ns: i64) -> Result<()> {
        ensure!(
            samples.len() % 2 == 0 && samples.len() <= 96_000,
            "Invalid stereo audio packet"
        );
        if !self.status.lock().unwrap().active {
            return Ok(());
        }
        if !self.queue.push(samples.to_vec(), source_qpc_ns) {
            let mut status = self.status.lock().unwrap();
            status.audio_queue_rejected_frames = self.queue.stats().rejected;
            status.error = Some("動画の音声保存が処理速度に追いつかず、録画を中止しました。音声はWAVから確認してください".into());
        }
        // The shared audio/WAV engine continues even when MP4 fails.
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AudioReport {
    pub origin_qpc_ns: i64,
    pub end_qpc_ns: i64,
    pub audio_frames: u64,
    pub peak_audio_queue_frames: u64,
    pub max_audio_jitter_frames: f64,
    pub audio_clock_adjustment_frames: i64,
    pub timestamp_gap_count: u64,
    pub audio_codec: &'static str,
}

/// Independently paced AAC track sharing the video's capture QPC clock.
pub struct AudioRecorder {
    sink: AudioSink,
    worker: Option<JoinHandle<Result<AudioReport>>>,
}
impl AudioRecorder {
    #[cfg(windows)]
    pub fn prepare(path: &Path) -> Result<Self> {
        ensure!(!path.exists(), "Audio output already exists");
        platform::prepare_audio(path)
    }
    #[cfg(all(target_os = "linux", feature = "linux-native"))]
    pub fn prepare(path: &Path) -> Result<Self> {
        ensure!(!path.exists(), "Audio output already exists");
        linux::prepare_audio(path)
    }
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
    pub fn prepare(_path: &Path) -> Result<Self> {
        anyhow::bail!(
            "Native audio recording requires Windows or Linux with the linux-native feature; see docs/linux.md"
        )
    }
    pub fn begin_at(&self, origin_qpc_ns: i64) -> Result<()> {
        let mut status = self.sink.status.lock().unwrap();
        ensure!(
            origin_qpc_ns > 0 && status.origin_qpc_ns == 0 && status.error.is_none(),
            "Audio track could not begin"
        );
        status.origin_qpc_ns = origin_qpc_ns;
        status.active = true;
        Ok(())
    }
    pub fn audio_sink(&self) -> AudioSink {
        self.sink.clone()
    }
    pub fn status(&self) -> VideoStatus {
        self.sink.status.lock().unwrap().clone()
    }
    pub fn request_stop_at(&self, cutoff_qpc_ns: i64) {
        self.sink.queue.stop_at(cutoff_qpc_ns);
    }
    pub fn stop_at(&mut self, cutoff_qpc_ns: i64) -> Result<AudioReport> {
        self.request_stop_at(cutoff_qpc_ns);
        self.worker
            .take()
            .ok_or_else(|| anyhow::anyhow!("Audio recorder already stopped"))?
            .join()
            .map_err(|_| anyhow::anyhow!("Audio recording worker panicked"))?
    }
}
impl Drop for AudioRecorder {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.stop_at(now_ns());
        }
    }
}

pub struct Recorder {
    sink: AudioSink,
    latest: Latest,
    worker: Option<JoinHandle<Result<VideoReport>>>,
}

// The source-ended path and caller stop requests reserve the same immutable
// cutoff, including while the worker is draining or has already finalized.
fn reserve_video_cutoff(status: &Mutex<VideoStatus>, requested: i64) -> i64 {
    let mut status = status.lock().unwrap();
    let requested = requested.max(status.origin_qpc_ns);
    *status.end_qpc_ns.get_or_insert(requested)
}

impl Recorder {
    #[cfg(windows)]
    pub fn start(path: &Path, config: VideoConfig) -> Result<Self> {
        config.validate()?;
        ensure!(!path.exists(), "Video output already exists");
        platform::start(path, config)
    }
    #[cfg(all(target_os = "linux", feature = "linux-native"))]
    pub fn start(path: &Path, config: VideoConfig) -> Result<Self> {
        config.validate()?;
        ensure!(!path.exists(), "Video output already exists");
        linux::start(path, config)
    }
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
    pub fn start(_path: &Path, _config: VideoConfig) -> Result<Self> {
        anyhow::bail!(
            "Native video recording requires Windows or Linux with the linux-native feature; see docs/linux.md"
        )
    }
    pub fn audio_sink(&self) -> AudioSink {
        self.sink.clone()
    }
    pub fn status(&self) -> VideoStatus {
        self.sink.status.lock().unwrap().clone()
    }
    pub fn latest_frame(&self) -> Option<VideoFrame> {
        self.latest.lock().unwrap().clone()
    }
    pub fn stop(&mut self) -> Result<VideoReport> {
        self.stop_at(now_ns())
    }
    /// Reserve and request the video's first stop boundary. This initiates stop;
    /// subsequent requests return the already chosen boundary rather than trim a
    /// draining/finalized file retroactively.
    pub fn request_stop_at(&self, requested_qpc_ns: i64) -> i64 {
        let cutoff = reserve_video_cutoff(&self.sink.status, requested_qpc_ns);
        self.sink.queue.stop_at(cutoff);
        cutoff
    }
    /// Keep the video cutoff fixed and drain delayed processed audio for 350 ms.
    pub fn stop_at(&mut self, cutoff_qpc_ns: i64) -> Result<VideoReport> {
        let worker = self
            .worker
            .take()
            .ok_or_else(|| anyhow::anyhow!("Recorder already stopped"))?;
        self.request_stop_at(cutoff_qpc_ns);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("Video recording worker panicked"))?
    }
}

pub struct Preview {
    latest: Latest,
    status: Arc<Mutex<VideoStatus>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Preview {
    #[cfg(windows)]
    pub fn open(source: VideoSource) -> Result<Self> {
        platform::preview(source)
    }
    #[cfg(all(target_os = "linux", feature = "linux-native"))]
    pub fn open(source: VideoSource) -> Result<Self> {
        linux::preview(source)
    }
    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
    pub fn open(_source: VideoSource) -> Result<Self> {
        anyhow::bail!(
            "Video preview requires Windows or Linux with the linux-native feature; see docs/linux.md"
        )
    }
    pub fn latest_frame(&self) -> Option<VideoFrame> {
        self.latest.lock().unwrap().clone()
    }
    pub fn status(&self) -> VideoStatus {
        self.status.lock().unwrap().clone()
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(windows)]
pub use spout::{SenderInfo, list_senders};
#[cfg(not(windows))]
#[derive(Clone, Debug, Serialize)]
pub struct SenderInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub active: bool,
}
#[cfg(all(target_os = "linux", feature = "linux-native"))]
pub use linux::list_senders;
#[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
pub fn list_senders() -> Result<Vec<SenderInfo>> {
    Ok(Vec::new())
}
impl Drop for Recorder {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.stop();
        }
    }
}

#[cfg(windows)]
pub fn now_ns() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static FREQ: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let frequency = *FREQ.get_or_init(|| {
        let mut f = 0;
        unsafe { QueryPerformanceFrequency(&mut f).expect("QPC frequency") };
        f
    });
    let mut ticks = 0;
    unsafe { QueryPerformanceCounter(&mut ticks).expect("QPC counter") };
    (ticks as i128 * 1_000_000_000 / frequency as i128) as i64
}
#[cfg(target_os = "linux")]
pub fn now_ns() -> i64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    time.tv_sec * 1_000_000_000 + time.tv_nsec
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn now_ns() -> i64 {
    0
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn source_and_caller_stop_reserve_one_cutoff_in_either_order() {
        use std::sync::mpsc;
        for source_first in [false, true] {
            let status = Arc::new(Mutex::new(VideoStatus {
                active: true,
                origin_qpc_ns: 10,
                ..Default::default()
            }));
            let recorder = Recorder {
                sink: AudioSink {
                    queue: Arc::new(AudioQueue::default()),
                    status: status.clone(),
                },
                latest: Arc::new(Mutex::new(None)),
                worker: None,
            };
            // A status read must never initiate stop.
            assert!(recorder.status().end_qpc_ns.is_none());
            assert!(recorder.sink.queue.stop().is_none());
            let (reserved, confirmed) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                if !source_first {
                    wait.recv().unwrap();
                }
                let cutoff = reserve_video_cutoff(&status, 120);
                reserved.send(cutoff).unwrap();
            });
            let expected = if source_first {
                assert_eq!(confirmed.recv().unwrap(), 120);
                120
            } else {
                assert_eq!(recorder.request_stop_at(90), 90);
                resume.send(()).unwrap();
                assert_eq!(confirmed.recv().unwrap(), 90);
                90
            };
            worker.join().unwrap();
            // Draining and finalized recordings keep the same already sealed end.
            for active in [true, false] {
                recorder.sink.status.lock().unwrap().active = active;
                assert_eq!(recorder.request_stop_at(50), expected);
                assert_eq!(recorder.status().end_qpc_ns, Some(expected));
                assert_eq!(recorder.sink.queue.stop(), Some(expected));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn source_ended_cutoff_keeps_two_native_tracks_while_draining_or_finished() -> Result<()> {
        use std::{
            fs, thread,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };
        struct TestRoot(std::path::PathBuf);
        impl Drop for TestRoot {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        for finished in [false, true] {
            let root = TestRoot(std::env::temp_dir().join(format!(
                "vsm-stop-race-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            )));
            fs::create_dir(&root.0)?;
            let primary = root.0.join("primary.mp4");
            let sidecar = root.0.join("game.m4a");
            let mut game = AudioRecorder::prepare(&sidecar)?;
            let mut recorder = Recorder::start(
                &primary,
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
            let origin = recorder.status().origin_qpc_ns;
            game.begin_at(origin)?;
            for first in (0..9_600).step_by(480) {
                let at = origin + first * 1_000_000_000 / 48_000;
                while now_ns() < at + 10_000_000 {
                    thread::sleep(Duration::from_millis(1));
                }
                recorder.audio_sink().push(&[0.125; 960], at)?;
                game.audio_sink().push(&[-0.0625; 960], at)?;
            }
            // Inject the recording worker's source-ended signal without opening Spout.
            recorder.sink.status.lock().unwrap().error = Some("simulated source ended".into());
            let deadline = Instant::now() + Duration::from_secs(5);
            let cutoff = loop {
                if let Some(cutoff) = recorder.status().end_qpc_ns {
                    break cutoff;
                }
                ensure!(Instant::now() < deadline, "source end was not reserved");
                thread::sleep(Duration::from_millis(1));
            };
            if finished {
                while recorder.status().active {
                    ensure!(Instant::now() < deadline, "recording worker did not finish");
                    thread::sleep(Duration::from_millis(1));
                }
            } else {
                ensure!(
                    recorder.status().active,
                    "expected the audio drain to remain active"
                );
            }
            // OFF confirmation arrives later with its earlier first-missing timestamp.
            let earlier = cutoff - 20_000_000;
            let selected = recorder.request_stop_at(earlier);
            assert_eq!(selected, cutoff);
            game.request_stop_at(selected);
            let video = recorder.stop_at(earlier)?;
            let audio = game.stop_at(selected)?;
            assert_eq!(video.end_qpc_ns, cutoff);
            assert_eq!(audio.end_qpc_ns, cutoff);
            assert_eq!(video.audio_frames, audio.audio_frames);
            let output = root.0.join("video.mp4");
            mp4_tracks::add_audio_track(&primary, &sidecar, &output)?;
            let decoded = decode_check(&output)?;
            assert!(decoded.video_frames > 0 && decoded.audio_frames > 0);
        }
        Ok(())
    }

    #[test]
    fn manual_audio_offset_is_bounded_and_zero_is_valid() {
        let mut config = VideoConfig {
            source: VideoSource::Synthetic {
                width: 16,
                height: 16,
            },
            fps: 30,
            bitrate: 3_000_000,
            start_qpc_ns: 0,
            audio_offset_ns: 0,
        };
        for offset in [-2_000_000_000, 0, 2_000_000_000] {
            config.audio_offset_ns = offset;
            assert!(config.validate().is_ok());
        }
        for offset in [i64::MIN, -2_000_000_001, 2_000_000_001, i64::MAX] {
            config.audio_offset_ns = offset;
            assert!(config.validate().is_err());
        }
    }
}

pub mod decode;
