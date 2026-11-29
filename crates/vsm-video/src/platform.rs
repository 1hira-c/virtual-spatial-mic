#[path = "hardware.rs"]
mod hardware;
use crate::{
    AudioSink, Latest, Preview, Recorder, VideoConfig, VideoEncoderInfo, VideoFrame, VideoReport,
    VideoSource, VideoStatus,
    flow::{
        AudioClock, AudioQueue, VideoPacer, VideoTimeline, audio_drain_deadline_ns,
        audio_output_bounds, audio_relative_time_ns, ns_to_frames, video_duration_100ns,
    },
    now_ns, pixels, reserve_video_cutoff,
    spout::Receiver,
};
use anyhow::{Context, Result, ensure};
use hardware::Hardware;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{
            CO_MTA_USAGE_COOKIE, COINIT_MULTITHREADED, CoDecrementMTAUsage, CoIncrementMTAUsage,
            CoInitializeEx, CoUninitialize,
        },
    },
    core::PCWSTR,
};

struct Com;
impl Com {
    fn open() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Media;
impl Media {
    fn open() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        Ok(Self)
    }
}
impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

// Preserve the process MTA even if the originating recording thread exits before
// the finalizer is scheduled. COM permits this usage cookie to cross threads.
struct MtaUsage(CO_MTA_USAGE_COOKIE);
impl MtaUsage {
    fn open() -> Result<Self> {
        Ok(Self(unsafe { CoIncrementMTAUsage()? }))
    }
}
impl Drop for MtaUsage {
    fn drop(&mut self) {
        unsafe {
            let _ = CoDecrementMTAUsage(self.0);
        }
    }
}

static ENCODER_SETUP: Mutex<()> = Mutex::new(());

const FINALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const FINALIZE_TIMEOUT_ERROR: &str = "動画の保存完了を30秒以内に確認できませんでした。音声WAVは保持されています。未完了の動画保存がある間は新しい録画を開始できません。解消しない場合はVSMを再起動してください";

#[derive(Default)]
struct FinalizeRegistry {
    state: Mutex<FinalizeState>,
}
#[derive(Default)]
struct FinalizeState {
    active: usize,
    stalled: bool,
}
impl FinalizeRegistry {
    fn available(&self) -> bool {
        !self.state.lock().unwrap().stalled
    }
    fn begin(&self) {
        self.state.lock().unwrap().active += 1;
    }
    fn stalled(&self) {
        let mut state = self.state.lock().unwrap();
        // Completion can race the caller's timeout. Never leave the process
        // blocked after every retained native resource has already been released.
        if state.active != 0 {
            state.stalled = true;
        }
    }
    fn complete(&self) {
        let mut state = self.state.lock().unwrap();
        state.active -= 1;
        if state.active == 0 {
            state.stalled = false;
        }
    }
}
fn finalizers() -> Arc<FinalizeRegistry> {
    static REGISTRY: OnceLock<Arc<FinalizeRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default).clone()
}

struct FinalizeResources {
    // Field order is intentional: release the writer before its matching
    // MFShutdown. The interface only crosses between MTA threads.
    writer: IMFSinkWriter,
    _hardware: Option<Hardware>,
    _media: Media,
    _mta: MtaUsage,
}
// The sink writer is created/used in MTA. A newly initialized MTA thread is the
// same COM apartment, and owns every remaining use and release after handoff.
unsafe impl Send for FinalizeResources {}

fn finalize_on_mta<T, F>(
    resources: T,
    operation: F,
    timeout: Duration,
    registry: Arc<FinalizeRegistry>,
) -> Result<()>
where
    T: Send + 'static,
    F: FnOnce(T) -> Result<()> + Send + 'static,
{
    let (send, receive) = mpsc::channel();
    registry.begin();
    let worker_registry = registry.clone();
    // Even a failed thread spawn must not drop a native writer on the caller
    // and reintroduce an unbounded Release/MFShutdown there.
    let resources = std::mem::ManuallyDrop::new(resources);
    let spawned = thread::Builder::new()
        .name("vsm-mf-finalize".into())
        .spawn(move || {
            // A failure to initialize COM must not release an MTA interface from
            // an uninitialized thread. Keep the one failed session quarantined
            // until process exit rather than invoking an unsafe native teardown.
            let com = match Com::open() {
                Ok(com) => com,
                Err(error) => {
                    worker_registry.stalled();
                    let _ = send.send(Err(anyhow::anyhow!(
                        "動画の保存終了スレッドを初期化できません。音声WAVは保持されています。VSMを再起動してください: {error}"
                    )));
                    return;
                }
            };
            let resources = std::mem::ManuallyDrop::into_inner(resources);
            let result = operation(resources);
            drop(com);
            // Only release the recording gate after both the writer and
            // MFShutdown have returned. Never join a stalled native finalizer.
            worker_registry.complete();
            let _ = send.send(result);
        });
    if let Err(error) = spawned {
        // The ManuallyDrop bundle retains its writer, MFStartup reference and
        // MTA usage cookie until process exit. No unsafe forced teardown.
        registry.stalled();
        return Err(error).context("動画の保存終了スレッドを開始できません。音声WAVは保持されています。VSMを再起動してください");
    }
    match receive.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            registry.stalled();
            anyhow::bail!(FINALIZE_TIMEOUT_ERROR)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            registry.stalled();
            anyhow::bail!(
                "動画の保存終了処理が異常終了しました。音声WAVは保持されています。VSMを再起動してください"
            )
        }
    }
}

// A partially configured writer can block in Release too. Every setup error
// hands it to the same isolated MTA instead of dropping it on the caller.
struct WriterSetup(Option<FinalizeResources>);
impl Drop for WriterSetup {
    fn drop(&mut self) {
        if let Some(resources) = self.0.take() {
            let _ = finalize_on_mta(
                resources,
                |resources| {
                    drop(resources);
                    Ok(())
                },
                FINALIZE_TIMEOUT,
                finalizers(),
            );
        }
    }
}
fn finalize_writer(resources: FinalizeResources) -> Result<()> {
    finalize_on_mta(
        resources,
        |resources| {
            // The whole synchronous native operation, including writer Release
            // and MFShutdown, belongs to this isolated MTA. The caller's deadline
            // never forces teardown or retries Finalize on a pending writer.
            let result = unsafe { resources.writer.Finalize() }
                .context("Windows MP4 writer could not finalize the recording");
            drop(resources);
            result
        },
        FINALIZE_TIMEOUT,
        finalizers(),
    )
}

struct CapturedPixels {
    pixels: Vec<u8>,
    acquired_qpc_ns: i64,
}

enum Capture {
    Spout(Receiver),
    Synthetic(u32, u32, u64),
}
impl Capture {
    fn open(source: VideoSource) -> Result<Self> {
        match source {
            VideoSource::Spout { sender_name } => Ok(Self::Spout(Receiver::open(&sender_name)?)),
            VideoSource::Synthetic { width, height } => {
                ensure!(
                    width % 2 == 0
                        && height % 2 == 0
                        && (16..=4096).contains(&width)
                        && (16..=4096).contains(&height),
                    "Invalid synthetic resolution"
                );
                Ok(Self::Synthetic(width, height, 0))
            }
        }
    }
    fn encoding_device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        match self {
            Self::Spout(receiver) => Some(receiver.encoding_device()),
            _ => None,
        }
    }
    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Spout(r) => r.dimensions(),
            Self::Synthetic(w, h, _) => (*w, *h),
        }
    }
    fn read(&mut self, fps: u32) -> Result<Option<CapturedPixels>> {
        match self {
            Self::Spout(r) => Ok(r.read()?.map(|frame| CapturedPixels {
                pixels: frame.pixels,
                acquired_qpc_ns: frame.acquired_qpc_ns,
            })),
            Self::Synthetic(w, h, frame) => {
                let acquired_qpc_ns = now_ns();
                let pixels = pixels::synthetic(*w, *h, *frame, fps);
                *frame += 1;
                Ok(Some(CapturedPixels {
                    pixels,
                    acquired_qpc_ns,
                }))
            }
        }
    }
}
fn set_latest(latest: &Latest, width: u32, height: u32, frame: CapturedPixels) {
    *latest.lock().unwrap() = Some(VideoFrame {
        width,
        height,
        qpc_ns: frame.acquired_qpc_ns,
        bgra: Arc::new(frame.pixels),
    });
}

pub(super) fn preview(source: VideoSource) -> Result<Preview> {
    let latest = Arc::new(Mutex::new(None));
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (worker_latest, worker_status, worker_cancel) =
        (latest.clone(), status.clone(), cancel.clone());
    let worker = thread::Builder::new()
        .name("vsm-video-preview".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let _com = Com::open()?;
                let mut capture = Capture::open(source)?;
                let (width, height) = capture.dimensions();
                let started = Instant::now();
                let first = capture.read(30)?;
                let first_frames = u64::from(first.is_some());
                if let Some(pixels) = first {
                    set_latest(&worker_latest, width, height, pixels);
                }
                *worker_status.lock().unwrap() = VideoStatus {
                    active: true,
                    width,
                    height,
                    frames: first_frames,
                    max_video_processing_ns: started.elapsed().as_nanos().min(u64::MAX as u128)
                        as u64,
                    ..Default::default()
                };
                let _ = ready_tx.send(Ok(()));
                let period = Duration::from_nanos(1_000_000_000 / 30);
                while !worker_cancel.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let frame = capture.read(30)?;
                    let captured = frame.is_some();
                    if let Some(pixels) = frame {
                        set_latest(&worker_latest, width, height, pixels);
                    }
                    let elapsed = started.elapsed();
                    {
                        let mut status = worker_status.lock().unwrap();
                        status.frames += u64::from(captured);
                        status.max_video_processing_ns = status
                            .max_video_processing_ns
                            .max(elapsed.as_nanos().min(u64::MAX as u128) as u64);
                    }
                    // Include readback work in the 30fps budget instead of adding
                    // 33ms after every read, which caps a 4K preview near 20fps.
                    thread::sleep(period.saturating_sub(elapsed));
                }
                Ok(())
            })();
            let mut status = worker_status.lock().unwrap();
            status.active = false;
            if let Err(error) = result {
                status.error = Some(error.to_string());
                let _ = ready_tx.send(Err(error.to_string()));
            }
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(())) => Ok(Preview {
            latest,
            status,
            cancel,
            worker: Some(worker),
        }),
        other => {
            cancel.store(true, Ordering::Relaxed);
            let _ = worker.join();
            anyhow::bail!("Could not start video preview: {other:?}")
        }
    }
}

struct PendingVideo {
    bytes: Vec<u8>,
    time_100ns: i64,
    acquired_qpc_ns: i64,
}

struct Encoder {
    writer: Option<IMFSinkWriter>,
    hardware: Option<Hardware>,
    info: Option<VideoEncoderInfo>,
    media: Option<Media>,
    mta: Option<MtaUsage>,
    video: u32,
    audio: u32,
    width: u32,
    height: u32,
    fps: u32,
    audio_frames: u64,
    video_frames: u64,
    audio_clock: AudioClock,
    pending_video: Option<PendingVideo>,
    last_video_acquired_qpc_ns: i64,
    finalized: bool,
}
impl Encoder {
    fn create(path: &Path, width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self> {
        Self::create_on_device(path, width, height, fps, bitrate, None)
    }
    fn create_on_device(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        capture_device: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    ) -> Result<Self> {
        // Local MFT registration is process-scoped. Serialize only topology
        // setup, including software/AAC setup, and unregister before releasing
        // this lock. No MutexGuard ever crosses to the native finalizer.
        let _setup = ENCODER_SETUP.lock().unwrap();
        Hardware::ensure_registration_available()?;
        let mut attempted_hardware = false;
        let result = Self::create_attempt(
            path,
            width,
            height,
            fps,
            bitrate,
            capture_device,
            true,
            &mut attempted_hardware,
        );
        match result {
            Ok(encoder) => Ok(encoder),
            Err(error) if attempted_hardware && finalizers().available() => {
                Hardware::ensure_registration_available()?;
                // The prior attempt owns this new output path and its native
                // writer has been released before reopening it for software.
                let reason = format!("{error:#}");
                let mut encoder = Self::create_attempt(
                    path, width, height, fps, bitrate, None, false, &mut false,
                )?;
                if let Some(info) = &mut encoder.info {
                    info.fallback_reason = Some(reason);
                }
                Ok(encoder)
            }
            Err(error) => Err(error),
        }
    }
    fn create_attempt(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        capture_device: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
        allow_hardware: bool,
        attempted_hardware: &mut bool,
    ) -> Result<Self> {
        ensure!(
            finalizers().available(),
            "未完了の動画保存があるため、新しい録画を開始できません。音声WAVは保持されています。解消しない場合はVSMを再起動してください"
        );
        // This startup reference follows the writer into quarantine on timeout,
        // independently of the calling worker's Media guard.
        let mta = MtaUsage::open()?;
        let media = Media::open()?;
        let (hardware, hardware_unavailable) = if allow_hardware && width > 0 && height > 0 {
            match Hardware::open(capture_device) {
                Ok(hardware) => (Some(hardware), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            }
        } else {
            (None, None)
        };
        *attempted_hardware = hardware.is_some();
        let filename: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.unwrap();
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0)?;
            if let Some(hardware) = &hardware {
                hardware.configure(&attributes)?;
            }
            attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            // Windows 8+ MPEG-4 sinks support files above 4GiB automatically;
            // no LARGE_MDAT/co64 opt-in exists. Preserve the default non-fragmented
            // sink rather than requesting MOOV-before-MDAT (an extra file copy).
            // https://learn.microsoft.com/windows/win32/medfound/mpeg-4-file-sink
            let writer = MFCreateSinkWriterFromURL(PCWSTR(filename.as_ptr()), None, &attributes)
                .context("Windows MP4 writer unavailable")?;
            let mut setup = WriterSetup(Some(FinalizeResources {
                writer,
                _hardware: hardware,
                _media: media,
                _mta: mta,
            }));
            let writer = &setup.0.as_ref().unwrap().writer;
            let video = if width > 0 && height > 0 {
                let output = MFCreateMediaType()?;
                output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
                video_attributes(&output, width, height, fps)?;
                let video = writer.AddStream(&output)?;
                let input = MFCreateMediaType()?;
                input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                video_attributes(&input, width, height, fps)?;
                writer
                    .SetInputMediaType(video, &input, None)
                    .context("Windows H.264 encoder unavailable")?;
                video
            } else {
                u32::MAX
            };
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24000)?;
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            let audio = writer.AddStream(&output)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192000)?;
            writer
                .SetInputMediaType(audio, &input, None)
                .context("Windows AAC encoder unavailable")?;
            let info = if let Some(hardware) = &setup.0.as_ref().unwrap()._hardware {
                Some(hardware.info(writer, video)?)
            } else if video != u32::MAX {
                Some(hardware::software_info(
                    writer,
                    video,
                    hardware_unavailable,
                )?)
            } else {
                None
            };
            writer.BeginWriting()?;
            if let Some(hardware) = &mut setup.0.as_mut().unwrap()._hardware {
                hardware.release_registration()?;
            }
            let FinalizeResources {
                writer,
                _hardware: hardware,
                _media: media,
                _mta: mta,
            } = setup.0.take().unwrap();
            Ok(Self {
                writer: Some(writer),
                hardware,
                info,
                media: Some(media),
                mta: Some(mta),
                video,
                audio,
                width,
                height,
                fps,
                audio_frames: 0,
                video_frames: 0,
                audio_clock: AudioClock::default(),
                pending_video: None,
                last_video_acquired_qpc_ns: 0,
                finalized: false,
            })
        }
    }
    fn video(&mut self, frame: &VideoFrame, time_100ns: i64) -> Result<()> {
        // Keep exactly one NV12 sample so its duration ends at the next actual
        // acquisition PTS. Frame rate gates work; it must not quantize timestamps.
        if let Some(previous) = self.pending_video.take() {
            let duration = video_duration_100ns(previous.time_100ns, time_100ns)?;
            self.write(self.video, &previous.bytes, previous.time_100ns, duration)?;
            self.last_video_acquired_qpc_ns = previous.acquired_qpc_ns;
        }
        let bytes = pixels::bgra_to_nv12(&frame.bgra, self.width, self.height)?;
        self.pending_video = Some(PendingVideo {
            bytes,
            time_100ns,
            acquired_qpc_ns: frame.qpc_ns,
        });
        self.video_frames += 1;
        Ok(())
    }
    fn finish_video(&mut self, cutoff_100ns: i64) -> Result<()> {
        if let Some(previous) = self.pending_video.take() {
            if cutoff_100ns <= previous.time_100ns {
                self.video_frames = self.video_frames.saturating_sub(1);
                return Ok(());
            }
            let duration = video_duration_100ns(previous.time_100ns, cutoff_100ns)?;
            self.write(self.video, &previous.bytes, previous.time_100ns, duration)?;
            self.last_video_acquired_qpc_ns = previous.acquired_qpc_ns;
        }
        Ok(())
    }
    fn audio_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let frames = bytes.len() / 4;
        let time = (self.audio_frames as i128 * 10_000_000 / 48000) as i64;
        let end = ((self.audio_frames + frames as u64) as i128 * 10_000_000 / 48000) as i64;
        self.write(self.audio, bytes, time, end - time)?;
        self.audio_frames += frames as u64;
        Ok(())
    }
    fn silence_until(&mut self, frame: u64) -> Result<()> {
        let zeros = [0u8; 4096 * 4];
        while self.audio_frames < frame {
            let count = (frame - self.audio_frames).min(4096) as usize;
            self.audio_bytes(&zeros[..count * 4])?;
        }
        Ok(())
    }
    fn audio(
        &mut self,
        samples: &[f32],
        at: i64,
        origin: i64,
        cutoff: Option<i64>,
        offset: i64,
    ) -> Result<()> {
        let available = samples.len() / 2;
        if available == 0 {
            return Ok(());
        }
        let span = self
            .audio_clock
            .advance(audio_relative_time_ns(at, origin, offset)?, available)?;
        let limit = cutoff.map(|at| ns_to_frames((at - origin).max(0)) as u64);
        let Some(bounds) = audio_output_bounds(span, self.audio_frames, limit) else {
            return Ok(());
        };
        let (start, end) = (bounds.start, bounds.end);
        self.silence_until(start)?;
        let count = (end - self.audio_frames) as usize;
        // Clip the source at recording boundaries, then interpolate very small
        // clock corrections across the packet. Never remove its first samples
        // or insert zeros merely because QPC jittered at a packet boundary.
        let full = (span.end - span.start).max(1) as f64;
        let source_start = ((self.audio_frames as i64 - span.start).max(0) as f64 / full
            * available as f64)
            .min(available as f64 - 1.);
        let source_end = ((end as i64 - span.start).max(0) as f64 / full * available as f64)
            .clamp(source_start + 1., available as f64)
            - 1.;
        let mut bytes = Vec::with_capacity(count * 4);
        for frame in 0..count {
            let position = if count == 1 {
                source_start
            } else {
                source_start + (source_end - source_start) * frame as f64 / (count - 1) as f64
            };
            let first = position.floor() as usize;
            let next = (first + 1).min(available - 1);
            let mix = (position - first as f64) as f32;
            for channel in 0..2 {
                let a = samples[first * 2 + channel];
                let b = samples[next * 2 + channel];
                let value = a + (b - a) * mix;
                let value = if value.is_finite() {
                    value.clamp(-1., 1.)
                } else {
                    0.
                };
                bytes.extend(((value * 32767.).round() as i16).to_le_bytes());
            }
        }
        self.audio_bytes(&bytes)
    }

    fn write(&self, stream: u32, bytes: &[u8], time: i64, duration: i64) -> Result<()> {
        unsafe {
            let sample = if stream == self.video {
                if let Some(hardware) = &self.hardware {
                    hardware.sample(bytes, self.width, self.height)?
                } else {
                    memory_sample(bytes)?
                }
            } else {
                memory_sample(bytes)?
            };
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.writer
                .as_ref()
                .context("Windows MP4 writer has already been finalized")?
                .WriteSample(stream, &sample)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        if !self.finalized {
            // Exactly one attempt, including failure and timeout. Drop must not
            // call Finalize again after a failed native finalization.
            self.finalized = true;
            // Error recovery still seals any already retained final image. A
            // successful recording calls finish_video with its exact cutoff first.
            let pending_result = if let Some(previous) = self.pending_video.take() {
                let result = self.write(
                    self.video,
                    &previous.bytes,
                    previous.time_100ns,
                    10_000_000 / self.fps as i64,
                );
                if result.is_ok() {
                    self.last_video_acquired_qpc_ns = previous.acquired_qpc_ns;
                }
                result
            } else {
                Ok(())
            };
            let finalization_result = finalize_writer(FinalizeResources {
                writer: self.writer.take().context("Missing Windows MP4 writer")?,
                _hardware: self.hardware.take(),
                _media: self
                    .media
                    .take()
                    .context("Missing Media Foundation lifetime")?,
                _mta: self.mta.take().context("Missing COM MTA lifetime")?,
            });
            match (pending_result, finalization_result) {
                (Err(write), Err(finish)) => anyhow::bail!("{write:#}; {finish:#}"),
                (Err(error), _) | (_, Err(error)) => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
fn memory_sample(bytes: &[u8]) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len().try_into()?)?;
        let mut pointer = std::ptr::null_mut();
        buffer.Lock(&mut pointer, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        Ok(sample)
    }
}
unsafe fn video_attributes(
    media: &IMFMediaType,
    width: u32,
    height: u32,
    fps: u32,
) -> windows::core::Result<()> {
    unsafe {
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
        media.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}

pub(super) fn start(path: &Path, config: VideoConfig) -> Result<Recorder> {
    let queue = Arc::new(AudioQueue::default());
    let worker_queue = queue.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let latest = Arc::new(Mutex::new(None));
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let (worker_latest, worker_status) = (latest.clone(), status.clone());
    let path = path.to_path_buf();
    let worker = thread::Builder::new()
        .name("vsm-video-record".into())
        .spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(
                    path,
                    config,
                    &worker_queue,
                    &worker_latest,
                    &worker_status,
                    &ready_tx,
                )
            })) {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!("Video recording worker panicked")),
            };
            worker_queue.close();
            let mut state = worker_status.lock().unwrap();
            state.active = false;
            if let Err(error) = &result {
                state.error = Some(format!("{error:#}"));
                let _ = ready_tx.send(Err(format!("{error:#}")));
            }
            result
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(20)) {
        Ok(Ok(())) => Ok(Recorder {
            sink: AudioSink { queue, status },
            latest,
            worker: Some(worker),
        }),
        other => {
            queue.stop_at(now_ns());
            let _ = worker.join();
            anyhow::bail!("Could not start video recording: {other:?}")
        }
    }
}
fn note_stop(
    queue: &AudioQueue,
    origin: i64,
    cutoff: &mut Option<i64>,
    drain_until: &mut i64,
    offset: i64,
) {
    if let Some(at) = queue.stop() {
        let at = at.max(origin);
        if cutoff.is_none_or(|previous| at < previous) {
            *cutoff = Some(at);
            *drain_until = audio_drain_deadline_ns(now_ns(), at, offset);
        }
    }
}

fn run(
    path: PathBuf,
    config: VideoConfig,
    queue: &AudioQueue,
    latest: &Latest,
    status: &Arc<Mutex<VideoStatus>>,
    ready: &mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<VideoReport> {
    let _com = Com::open()?;
    let _media = Media::open()?;
    let mut capture = Capture::open(config.source.clone())?;
    let (width, height) = capture.dimensions();
    let first = capture
        .read(config.fps)?
        .context("Spout映像がまだ到着していません。送信元のカメラを開いてください")?;
    set_latest(latest, width, height, first);
    let capture_device = capture.encoding_device();
    let mut encoder = Encoder::create_on_device(
        &path,
        width,
        height,
        config.fps,
        config.bitrate,
        capture_device.as_ref(),
    )?;
    let origin = if config.start_qpc_ns <= 0 {
        if let Some(frame) = capture.read(config.fps)? {
            set_latest(latest, width, height, frame);
        }
        now_ns()
    } else {
        config.start_qpc_ns
    };
    // Auto-origin follows this acquisition, so an already available image can
    // be held at PTS0. An explicit older fixture origin keeps the real positive
    // acquisition PTS instead of backdating startup through encoder warm-up.
    let initial = latest
        .lock()
        .unwrap()
        .clone()
        .context("Missing initial video frame")?;
    let first_video_acquired_qpc_ns = initial.qpc_ns;
    let mut timeline = VideoTimeline::new(origin);
    encoder.video(
        &initial,
        timeline.acquired(initial.qpc_ns.max(origin), None).unwrap(),
    )?;
    *status.lock().unwrap() = VideoStatus {
        active: true,
        width,
        height,
        origin_qpc_ns: origin,
        frames: encoder.video_frames,
        encoder: encoder.info.clone(),
        ..Default::default()
    };
    let _ = ready.send(Ok(()));
    let mut cutoff = None;
    let mut drain_until = 0;
    let mut repeated = 0;
    let mut failure = None;
    let mut pacer = VideoPacer {
        next: 1,
        skipped: 0,
    };
    let mut max_video_processing_ns = 0;
    loop {
        let now = now_ns();
        note_stop(
            queue,
            origin,
            &mut cutoff,
            &mut drain_until,
            config.audio_offset_ns,
        );
        if failure.is_none() {
            let error = status.lock().unwrap().error.clone();
            if let Some(error) = error {
                failure = Some(error);
                let at = reserve_video_cutoff(status, now);
                queue.stop_at(at);
                cutoff = Some(at);
                drain_until = audio_drain_deadline_ns(now, at, config.audio_offset_ns);
            }
        }
        // Drain available audio before expensive 4K readback/conversion/encode.
        // A slow video frame can reduce video fps, but cannot starve voice.
        let audio_started = Instant::now();
        let mut audio_waiting = false;
        while let Some((at, frames)) = queue.front_timing() {
            note_stop(
                queue,
                origin,
                &mut cutoff,
                &mut drain_until,
                config.audio_offset_ns,
            );
            if frames > 0
                && cutoff.is_none()
                && config.audio_offset_ns > 0
                && !encoder.audio_clock.due(
                    audio_relative_time_ns(at, origin, config.audio_offset_ns)?,
                    frames,
                    now_ns() - origin,
                )?
            {
                audio_waiting = true;
                break;
            }
            let packet = queue.pop().expect("Single audio queue consumer");
            encoder.audio(
                &packet.samples,
                packet.at,
                origin,
                cutoff,
                config.audio_offset_ns,
            )?;
            if audio_started.elapsed() >= Duration::from_millis(50) {
                break;
            }
        }
        let now = now_ns();
        if !cutoff.is_some_and(|at| now >= at)
            && pacer.due(origin, now, cutoff, config.fps).is_some()
        {
            let started = Instant::now();
            let captured = capture.read(config.fps);
            // Stop may have arrived while a texture mutex or GPU readback blocked.
            note_stop(
                queue,
                origin,
                &mut cutoff,
                &mut drain_until,
                config.audio_offset_ns,
            );
            match captured {
                Ok(Some(frame)) => {
                    if let Some(time) = timeline.acquired(frame.acquired_qpc_ns, cutoff) {
                        set_latest(latest, width, height, frame);
                        // Never retain the preview pointer lock across a native
                        // WriteSample call, which may wait for the encoder/GPU.
                        let frame = { latest.lock().unwrap().clone() };
                        if let Some(frame) = frame {
                            encoder.video(&frame, time)?;
                        }
                    } else {
                        pacer.skipped += 1;
                    }
                }
                Ok(None) => {
                    repeated += 1;
                    // A repeat represents a hold at the current time. It does
                    // not pretend the old image was acquired again by Spout.
                    if let Some(time) = timeline.acquired(now_ns(), cutoff) {
                        // Never retain the preview pointer lock across a native
                        // WriteSample call, which may wait for the encoder/GPU.
                        let frame = { latest.lock().unwrap().clone() };
                        if let Some(frame) = frame {
                            encoder.video(&frame, time)?;
                        }
                    } else {
                        pacer.skipped += 1;
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    let at = reserve_video_cutoff(status, now_ns());
                    status.lock().unwrap().error = Some(error.clone());
                    failure = Some(error);
                    queue.stop_at(at);
                    cutoff = Some(at);
                    drain_until = audio_drain_deadline_ns(now_ns(), at, config.audio_offset_ns);
                }
            }
            max_video_processing_ns = max_video_processing_ns
                .max(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        }
        let stats = queue.stats();
        {
            let mut state = status.lock().unwrap();
            state.frames = encoder.video_frames;
            state.audio_frames = encoder.audio_frames;
            state.repeated_frames = repeated;
            state.skipped_frames = pacer.skipped;
            state.queued_audio_frames = stats.frames;
            state.peak_audio_queue_frames = stats.peak;
            state.audio_queue_rejected_frames = stats.rejected;
            state.max_video_processing_ns = max_video_processing_ns;
            state.max_audio_jitter_frames = encoder.audio_clock.max_jitter_frames;
            state.audio_clock_adjustment_frames = encoder.audio_clock.adjusted_frames;
        }
        if cutoff.is_some_and(|at| now_ns() >= at) && now_ns() >= drain_until && stats.frames == 0 {
            break;
        }
        let next = pacer.next_ns(origin, config.fps);
        let wait = if cutoff.is_some_and(|at| now_ns() >= at) {
            Duration::from_millis(5)
        } else {
            Duration::from_nanos((next - now_ns()).clamp(0, 20_000_000) as u64)
        };
        if audio_waiting {
            queue.wait_until_due(wait);
        } else {
            queue.wait(wait);
        }
    }
    let end = cutoff.unwrap();
    let end_frames = ns_to_frames((end - origin).max(0)) as u64;
    encoder.silence_until(end_frames)?;
    encoder.finish_video((end - origin).max(0) / 100)?;
    encoder.finish()?;
    let stats = queue.stats();
    ensure!(
        stats.rejected == 0,
        "動画の音声保存キューが上限に達し、{:.3}秒の音声を保持できなかったため録画は失敗しました。音声はWAVから確認してください",
        stats.rejected as f64 / 48_000.
    );
    let warning = match (failure, pacer.skipped) {
        (Some(error), _) => Some(error),
        (None, skipped) if skipped > 0 => Some(format!(
            "映像処理が30fpsに追いつかず{skipped}フレームを間引きました。音声と収録時刻は維持しています"
        )),
        _ => None,
    };
    Ok(VideoReport {
        path: path.to_string_lossy().into_owned(),
        width,
        height,
        fps: config.fps,
        video_frames: encoder.video_frames,
        audio_frames: encoder.audio_frames,
        repeated_frames: repeated,
        skipped_frames: pacer.skipped,
        peak_audio_queue_frames: stats.peak,
        max_video_processing_ns,
        max_audio_jitter_frames: encoder.audio_clock.max_jitter_frames,
        audio_clock_adjustment_frames: encoder.audio_clock.adjusted_frames,
        origin_qpc_ns: origin,
        end_qpc_ns: end,
        audio_timestamp_basis: "capture_source_qpc_plus_manual_offset",
        audio_offset_ns: config.audio_offset_ns,
        video_timestamp_basis: "receiver_texture_acquisition_qpc_before_cpu_readback",
        first_video_acquired_qpc_ns,
        last_video_acquired_qpc_ns: encoder.last_video_acquired_qpc_ns,
        encoder: encoder.info.clone(),
        video_codec: "H.264",
        audio_codec: "AAC",
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn timed_out_finalization_retains_resources_and_blocks_until_cleanup() -> Result<()> {
        struct Retained {
            released: Arc<AtomicBool>,
        }
        impl Drop for Retained {
            fn drop(&mut self) {
                self.released.store(true, Ordering::Release);
            }
        }
        let registry = Arc::new(FinalizeRegistry::default());
        let released = Arc::new(AtomicBool::new(false));
        let (resume, paused) = mpsc::channel();
        let started = Instant::now();
        let result = finalize_on_mta(
            Retained {
                released: released.clone(),
            },
            move |resource| {
                paused.recv().context("missing test resume")?;
                drop(resource);
                Ok(())
            },
            Duration::from_millis(20),
            registry.clone(),
        );
        assert!(result.unwrap_err().to_string().contains("30秒"));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!released.load(Ordering::Acquire));
        assert!(!registry.available());
        resume.send(())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !released.load(Ordering::Acquire) || !registry.available() {
            ensure!(
                Instant::now() < deadline,
                "late finalization did not release resources"
            );
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn failed_finalization_is_reported_once_without_retaining_the_gate() -> Result<()> {
        let registry = Arc::new(FinalizeRegistry::default());
        let calls = Arc::new(AtomicU32::new(0));
        let worker_calls = calls.clone();
        let error = finalize_on_mta(
            (),
            move |()| {
                worker_calls.fetch_add(1, Ordering::Relaxed);
                anyhow::bail!("simulated native finalization failure")
            },
            Duration::from_secs(2),
            registry.clone(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("simulated"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(registry.available());
        Ok(())
    }

    #[test]
    fn failed_native_setup_releases_registration_before_another_recording() -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _com = Com::open()?;
        let root = std::env::temp_dir().join(format!(
            "vsm-failed-setup-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            // Zero fps is rejected by both hardware and software topology setup,
            // after a native output writer has already been created.
            let started = Instant::now();
            ensure!(
                Encoder::create(&root.join("invalid.mp4"), 128, 72, 0, 500_000).is_err(),
                "invalid native setup unexpectedly succeeded"
            );
            ensure!(
                started.elapsed() < Duration::from_secs(5),
                "failed setup blocked cleanup"
            );
            ensure!(finalizers().available(), "setup retained a native writer");
            Hardware::ensure_registration_available()?;
            let mut next = Encoder::create(&root.join("next.m4a"), 0, 0, 30, 0)?;
            next.audio_bytes(&[0; 4 * 4_800])?;
            next.finish()?;
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn software_fallback_is_classified_from_the_actual_transform() -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _com = Com::open()?;
        let path = std::env::temp_dir().join(format!(
            "vsm-software-topology-{}-{}.mp4",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let result = (|| -> Result<()> {
            let setup = ENCODER_SETUP.lock().unwrap();
            let mut encoder =
                Encoder::create_attempt(&path, 128, 72, 30, 500_000, None, false, &mut false)?;
            drop(setup);
            let info = encoder
                .info
                .as_ref()
                .context("missing software encoder info")?;
            ensure!(
                info.backend == "media_foundation_software" && info.adapter.is_none(),
                "software topology was misclassified: {info:?}"
            );
            encoder.video(
                &VideoFrame {
                    width: 128,
                    height: 72,
                    qpc_ns: now_ns(),
                    bgra: Arc::new(pixels::synthetic(128, 72, 0, 30)),
                },
                0,
            )?;
            encoder.audio_bytes(&[0; 4 * 4_800])?;
            encoder.finish_video(1_000_000)?;
            encoder.finish()?;
            let decoded = decode_check(&path)?;
            ensure!(
                decoded.video_frames > 0 && decoded.audio_frames > 0,
                "empty software fallback"
            );
            Ok(())
        })();
        let _ = std::fs::remove_file(&path);
        result
    }

    #[test]
    fn native_aac_finalizes_repeatedly() -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _com = Com::open()?;
        let root = std::env::temp_dir().join(format!(
            "vsm-async-finalize-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            for index in 0..3 {
                let path = root.join(format!("audio-{index}.m4a"));
                let mut encoder = Encoder::create(&path, 0, 0, 30, 0)?;
                encoder.audio_bytes(&[0; 4 * 4_800])?;
                encoder.finish()?;
                assert!(encoder.finalized && encoder.writer.is_none());
                // A second request and Drop must not issue another native Finalize.
                encoder.finish()?;
                drop(encoder);
                let bytes = std::fs::read(&path)?;
                ensure!(
                    bytes.windows(4).any(|word| word == b"moov"),
                    "AAC file lacks moov"
                );
                std::fs::remove_file(path)?;
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn native_h264_aac_stops_and_decodes_repeatedly() -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let root = std::env::temp_dir().join(format!(
            "vsm-native-video-finalize-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            for index in 0..2 {
                let path = root.join(format!("video-{index}.mp4"));
                let mut recorder = Recorder::start(
                    &path,
                    VideoConfig {
                        source: VideoSource::Synthetic {
                            width: 1280,
                            height: 720,
                        },
                        fps: 30,
                        bitrate: 8_000_000,
                        start_qpc_ns: 0,
                        audio_offset_ns: 0,
                    },
                )?;
                let origin = recorder.status().origin_qpc_ns;
                for frame in (0..12_000).step_by(480) {
                    let at = origin + frame * 1_000_000_000 / 48_000;
                    while now_ns() < at + 10_000_000 {
                        thread::sleep(Duration::from_millis(1));
                    }
                    recorder.audio_sink().push(&[0.125; 960], at)?;
                }
                let report = recorder.stop_at(now_ns())?;
                ensure!(
                    report.video_frames > 0 && report.audio_frames > 0,
                    "empty recording"
                );
                let decoded = decode_check(&path)?;
                ensure!(
                    decoded.video_frames > 0 && decoded.audio_nonzero_samples > 0,
                    "undecodable recording"
                );
                std::fs::remove_file(path)?;
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn clock_rounding_preserves_256_frame_blocks() {
        for frame in (0..48_000 * 10).step_by(256) {
            let ns = frame as i64 * 1_000_000_000 / 48000;
            assert_eq!(ns_to_frames(ns), frame as i64);
        }
        assert_eq!(ns_to_frames(-1_000_000_000), -48_000);
    }
}

/// Read container-native stream types through Media Foundation (no external tool).
pub fn inspect(path: &Path) -> Result<(u32, u32, u32, u32)> {
    let _com = Com::open()?;
    let _media = Media::open()?;
    let filename: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    unsafe {
        let reader = MFCreateSourceReaderFromURL(PCWSTR(filename.as_ptr()), None)?;
        let video = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)?;
        let audio = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)?;
        ensure!(
            video.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264,
            "MP4 video is not H.264"
        );
        ensure!(
            audio.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_AAC,
            "MP4 audio is not AAC"
        );
        let size = video.GetUINT64(&MF_MT_FRAME_SIZE)?;
        Ok((
            (size >> 32) as u32,
            size as u32,
            audio.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
            audio.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?,
        ))
    }
}

#[derive(Debug, serde::Serialize)]
pub struct DecodeReport {
    pub video_frames: u64,
    pub video_changed_frames: u64,
    pub video_end_100ns: i64,
    pub audio_frames: u64,
    pub audio_nonzero_samples: u64,
    pub audio_end_100ns: i64,
}
/// Developer diagnostic: decode both streams with Windows built-in codecs.
pub fn decode_check(path: &Path) -> Result<DecodeReport> {
    let _com = Com::open()?;
    let _media = Media::open()?;
    let filename: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut report = DecodeReport {
        video_frames: 0,
        video_changed_frames: 0,
        video_end_100ns: 0,
        audio_frames: 0,
        audio_nonzero_samples: 0,
        audio_end_100ns: 0,
    };
    unsafe {
        for audio in [false, true] {
            let reader = MFCreateSourceReaderFromURL(PCWSTR(filename.as_ptr()), None)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let stream = if audio {
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32
            } else {
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
            };
            reader.SetStreamSelection(stream, true)?;
            let media = MFCreateMediaType()?;
            media.SetGUID(
                &MF_MT_MAJOR_TYPE,
                if audio {
                    &MFMediaType_Audio
                } else {
                    &MFMediaType_Video
                },
            )?;
            media.SetGUID(
                &MF_MT_SUBTYPE,
                if audio {
                    &MFAudioFormat_PCM
                } else {
                    &MFVideoFormat_NV12
                },
            )?;
            if audio {
                media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
            }
            reader.SetCurrentMediaType(stream, None, &media)?;
            let mut previous_hash = None;
            loop {
                let mut flags = 0;
                let mut time = 0;
                let mut sample = None;
                reader.ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
                if let Some(sample) = sample {
                    let end = time + sample.GetSampleDuration()?;
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let mut pointer = std::ptr::null_mut();
                    let mut length = 0;
                    buffer.Lock(&mut pointer, None, Some(&mut length))?;
                    let bytes = std::slice::from_raw_parts(pointer, length as usize);
                    if audio {
                        report.audio_frames += length as u64 / 4;
                        report.audio_nonzero_samples += bytes
                            .chunks_exact(2)
                            .filter(|sample| sample[0] != 0 || sample[1] != 0)
                            .count() as u64;
                        report.audio_end_100ns = end;
                    } else {
                        report.video_frames += 1;
                        report.video_end_100ns = end;
                        let mut hash = 14695981039346656037u64;
                        for value in bytes {
                            hash = (hash ^ *value as u64).wrapping_mul(1099511628211);
                        }
                        if previous_hash.is_some_and(|prior| prior != hash) {
                            report.video_changed_frames += 1;
                        }
                        previous_hash = Some(hash);
                    }
                    buffer.Unlock()?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
        }
    }
    Ok(report)
}

pub(super) fn encode_mix(path: &Path, microphone: &Path, game: &Path, frames: u64) -> Result<()> {
    let _com = Com::open()?;
    let mut encoder = Encoder::create(path, 0, 0, 30, 0)?;
    let mut pcm = Vec::new();
    crate::decode::mix_recorded_audio(microphone, game, frames, |samples| {
        pcm.clear();
        pcm.extend(
            samples
                .iter()
                .flat_map(|sample| ((*sample * 32767.).round() as i16).to_le_bytes()),
        );
        encoder.audio_bytes(&pcm)
    })?;
    encoder.finish()
}

/// Warm the native AAC encoder before video chooses its common clock origin.
pub(super) fn prepare_audio(path: &Path) -> Result<crate::AudioRecorder> {
    let queue = Arc::new(AudioQueue::default());
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let (worker_queue, worker_status) = (queue.clone(), status.clone());
    let path = path.to_owned();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("vsm-game-aac".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> Result<crate::AudioReport> {
                    let _com = Com::open()?;
                    let _media = Media::open()?;
                    let mut encoder = Encoder::create(&path, 0, 0, 30, 0)?;
                    let _ = ready_tx.send(Ok(()));
                    let origin = loop {
                        ensure!(
                            worker_queue.stop().is_none(),
                            "Audio recording cancelled before start"
                        );
                        let origin = worker_status.lock().unwrap().origin_qpc_ns;
                        if origin > 0 {
                            break origin;
                        }
                        thread::sleep(Duration::from_millis(5));
                    };
                    let mut stop_seen = None;
                    let mut last_packet_end = None;
                    let mut timestamp_gap_count = 0;
                    loop {
                        if let Some(error) = worker_status.lock().unwrap().error.clone() {
                            anyhow::bail!(error);
                        }
                        let cutoff = worker_queue.stop().map(|at| at.max(origin));
                        if cutoff.is_some() {
                            stop_seen.get_or_insert_with(Instant::now);
                        }
                        if let Some((at, frames)) = worker_queue.front_timing() {
                            // Keep one second before committing game samples. This lets
                            // confirmed Spout OFF retain its first observed cutoff.
                            if cutoff.is_none() && at > now_ns().saturating_sub(1_000_000_000) {
                                worker_queue.wait_until_due(Duration::from_millis(10));
                                continue;
                            }
                            let packet = worker_queue
                                .pop()
                                .expect("Single game audio queue consumer");
                            if frames > 0 {
                                if last_packet_end
                                    .is_some_and(|end: i64| (packet.at - end).abs() > 50_000_000)
                                {
                                    // Silent/non-rendering intervals are real gaps, not
                                    // sample-clock drift. Keep their absolute QPC location.
                                    encoder.audio_clock = AudioClock::default();
                                    timestamp_gap_count += 1;
                                }
                                last_packet_end =
                                    Some(packet.at + frames as i64 * 1_000_000_000 / 48000);
                                encoder.audio(&packet.samples, packet.at, origin, cutoff, 0)?;
                            }
                        } else if cutoff.is_none() {
                            // No-render streams can produce no packets at all. Fill only
                            // the committed past, keeping the hold window for late data.
                            let due =
                                ns_to_frames((now_ns() - origin - 1_000_000_000).max(0)) as u64;
                            encoder.silence_until(due)?;
                            worker_queue.wait(Duration::from_millis(10));
                        } else if stop_seen
                            .is_some_and(|seen| seen.elapsed() >= Duration::from_millis(350))
                        {
                            break;
                        } else {
                            worker_queue.wait(Duration::from_millis(5));
                        }
                        let stats = worker_queue.stats();
                        let mut state = worker_status.lock().unwrap();
                        state.audio_frames = encoder.audio_frames;
                        state.end_qpc_ns = cutoff;
                        state.queued_audio_frames = stats.frames;
                        state.peak_audio_queue_frames = stats.peak;
                        state.audio_queue_rejected_frames = stats.rejected;
                    }
                    let cutoff = worker_queue.stop().unwrap().max(origin);
                    let limit = ns_to_frames(cutoff - origin) as u64;
                    ensure!(
                        encoder.audio_frames <= limit,
                        "Game audio was committed beyond the recording cutoff"
                    );
                    encoder.silence_until(limit)?;
                    encoder.finish()?;
                    let stats = worker_queue.stats();
                    ensure!(
                        stats.rejected == 0,
                        "VRChat音声の保存キューが上限に達しました"
                    );
                    Ok(crate::AudioReport {
                        origin_qpc_ns: origin,
                        end_qpc_ns: cutoff,
                        audio_frames: encoder.audio_frames,
                        peak_audio_queue_frames: stats.peak,
                        max_audio_jitter_frames: encoder.audio_clock.max_jitter_frames,
                        audio_clock_adjustment_frames: encoder.audio_clock.adjusted_frames,
                        timestamp_gap_count,
                        audio_codec: "AAC",
                    })
                },
            ))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Game audio encoder panicked")));
            worker_queue.close();
            let mut state = worker_status.lock().unwrap();
            state.active = false;
            if let Err(error) = &result {
                state.error = Some(format!("{error:#}"));
                let _ = ready_tx.send(Err(format!("{error:#}")));
            }
            result
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(20)) {
        Ok(Ok(())) => Ok(crate::AudioRecorder {
            sink: AudioSink { queue, status },
            worker: Some(worker),
        }),
        other => {
            queue.stop_at(now_ns());
            let _ = worker.join();
            anyhow::bail!("Could not start game audio encoder: {other:?}")
        }
    }
}
