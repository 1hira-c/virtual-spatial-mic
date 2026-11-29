//! Spout2PW receiver and hardware-first recorder using isolated LGPL FFmpeg.
use crate::{
    AudioRecorder, AudioReport, AudioSink, Latest, Preview, Recorder, SenderInfo, VideoConfig,
    VideoEncoderInfo, VideoFrame, VideoReport, VideoSource, VideoStatus,
    flow::{
        AudioClock, AudioQueue, VideoPacer, VideoTimeline, audio_drain_deadline_ns,
        audio_output_bounds, audio_relative_time_ns, ns_to_frames,
    },
    now_ns, pixels, reserve_video_cutoff,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn vsm_pw_list(
        data: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, u32, u64, *const c_char),
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_pw_open(serial: u64, error: *mut c_char, size: usize) -> *mut c_void;
    fn vsm_pw_next(
        handle: *mut c_void,
        timeout: c_int,
        pixels: *mut *const u8,
        width: *mut u32,
        height: *mut u32,
        acquired: *mut i64,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_pw_close(handle: *mut c_void);
    fn vsm_av_open(
        path: *const c_char,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        error: *mut c_char,
        size: usize,
    ) -> *mut c_void;
    fn vsm_av_video(
        handle: *mut c_void,
        pixels: *const u8,
        pts: i64,
        duration: i64,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_av_audio(
        handle: *mut c_void,
        samples: *const f32,
        frames: u32,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_av_finish(handle: *mut c_void, error: *mut c_char, size: usize) -> c_int;
    fn vsm_av_close(handle: *mut c_void);
    fn vsm_av_encoder_name(handle: *mut c_void) -> *const c_char;
    fn vsm_av_encoder_adapter(handle: *mut c_void) -> *const c_char;
    fn vsm_av_encoder_fallback(handle: *mut c_void) -> *const c_char;
}
fn native_error(error: &[c_char]) -> anyhow::Error {
    anyhow::anyhow!(
        unsafe { CStr::from_ptr(error.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    )
}
struct Sender {
    serial: u64,
    name: String,
}
fn senders() -> Result<Vec<Sender>> {
    unsafe extern "C" fn collect(data: *mut c_void, _: u32, serial: u64, name: *const c_char) {
        // C calls synchronously, with a valid string, while this Vec is borrowed.
        let senders = unsafe { &mut *data.cast::<Vec<Sender>>() };
        senders.push(Sender {
            serial,
            name: unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned(),
        });
    }
    let mut senders: Vec<Sender> = Vec::new();
    let mut error = [0; 512];
    if unsafe {
        vsm_pw_list(
            (&mut senders as *mut Vec<Sender>).cast(),
            collect,
            error.as_mut_ptr(),
            error.len(),
        )
    } < 0
    {
        return Err(native_error(&error));
    }
    senders.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(senders)
}
pub fn list_senders() -> Result<Vec<SenderInfo>> {
    Ok(senders()?
        .into_iter()
        .map(|s| SenderInfo {
            name: s.name,
            width: 0,
            height: 0,
            format: 0,
            active: true,
        })
        .collect())
}
struct Receiver(NonNull<c_void>);
impl Receiver {
    fn open(name: &str) -> Result<Self> {
        let mut candidates = senders()?
            .into_iter()
            .filter(|s| name.is_empty() || s.name == name);
        let sender = candidates.next().context("Spout2PW sender is not available. Launch the sender through Spout2PW in the same Proton prefix")?;
        ensure!(
            candidates.next().is_none(),
            "Several Spout2PW senders match {name:?}; use unique sender names/prefixes"
        );
        let mut error = [0; 512];
        let handle = unsafe { vsm_pw_open(sender.serial, error.as_mut_ptr(), error.len()) };
        Ok(Self(
            NonNull::new(handle).ok_or_else(|| native_error(&error))?,
        ))
    }
    fn next(&mut self, timeout: i32) -> Result<Option<VideoFrame>> {
        let (mut data, mut width, mut height, mut acquired) = (std::ptr::null(), 0, 0, 0);
        let mut error = [0; 512];
        let result = unsafe {
            vsm_pw_next(
                self.0.as_ptr(),
                timeout,
                &mut data,
                &mut width,
                &mut height,
                &mut acquired,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        if result < 0 {
            return Err(native_error(&error));
        }
        if result == 0 {
            return Ok(None);
        }
        ensure!(
            !data.is_null() && (1..=4096).contains(&width) && (1..=4096).contains(&height),
            "Invalid native video buffer"
        );
        let bytes =
            unsafe { std::slice::from_raw_parts(data, width as usize * height as usize * 4) }
                .to_vec();
        Ok(Some(VideoFrame {
            width,
            height,
            qpc_ns: acquired,
            bgra: Arc::new(bytes),
        }))
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        unsafe { vsm_pw_close(self.0.as_ptr()) };
    }
}
enum Source {
    PipeWire(Receiver),
    Synthetic {
        width: u32,
        height: u32,
        frame: u64,
        due: i64,
    },
}
impl Source {
    fn open(source: VideoSource) -> Result<Self> {
        Ok(match source {
            VideoSource::Spout { sender_name } => Self::PipeWire(Receiver::open(&sender_name)?),
            VideoSource::Synthetic { width, height } => {
                ensure!(
                    (16..=4096).contains(&width)
                        && (16..=4096).contains(&height)
                        && width % 2 == 0
                        && height % 2 == 0,
                    "Invalid synthetic dimensions"
                );
                Self::Synthetic {
                    width,
                    height,
                    frame: 0,
                    due: now_ns(),
                }
            }
        })
    }
    fn next(&mut self) -> Result<Option<VideoFrame>> {
        match self {
            Self::PipeWire(receiver) => receiver.next(10),
            Self::Synthetic {
                width,
                height,
                frame,
                due,
            } => {
                let at = now_ns();
                if at < *due {
                    thread::sleep(Duration::from_millis(2));
                    return Ok(None);
                }
                let bgra = pixels::synthetic(*width, *height, *frame, 30);
                *frame += 1;
                *due = at + 33_333_333;
                Ok(Some(VideoFrame {
                    width: *width,
                    height: *height,
                    qpc_ns: at,
                    bgra: Arc::new(bgra),
                }))
            }
        }
    }
    fn first(&mut self) -> Result<VideoFrame> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(frame) = self.next()? {
                return Ok(frame);
            }
            ensure!(
                Instant::now() < deadline,
                "Spout2PW did not deliver a video frame within 8 seconds"
            );
        }
    }
}
struct Encoder(NonNull<c_void>);
impl Encoder {
    fn open(path: &Path, width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self> {
        ensure!(
            width == 0
                || (width >= 16
                    && height >= 16
                    && width.is_multiple_of(2)
                    && height.is_multiple_of(2)),
            "H.264 requires even dimensions of at least 16 pixels"
        );
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut error = [0; 512];
        let handle = unsafe {
            vsm_av_open(
                path.as_ptr(),
                width,
                height,
                fps,
                bitrate,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        Ok(Self(
            NonNull::new(handle).ok_or_else(|| native_error(&error))?,
        ))
    }
    fn video(&mut self, frame: &VideoFrame, pts: i64, duration: i64) -> Result<()> {
        ensure!(duration > 0, "Video duration must be positive");
        let mut error = [0; 512];
        if unsafe {
            vsm_av_video(
                self.0.as_ptr(),
                frame.bgra.as_ptr(),
                pts,
                duration,
                error.as_mut_ptr(),
                error.len(),
            )
        } < 0
        {
            return Err(native_error(&error));
        }
        Ok(())
    }
    fn audio(&mut self, samples: &[f32]) -> Result<()> {
        let mut error = [0; 512];
        if unsafe {
            vsm_av_audio(
                self.0.as_ptr(),
                samples.as_ptr(),
                (samples.len() / 2) as u32,
                error.as_mut_ptr(),
                error.len(),
            )
        } < 0
        {
            return Err(native_error(&error));
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let mut error = [0; 512];
        if unsafe { vsm_av_finish(self.0.as_ptr(), error.as_mut_ptr(), error.len()) } < 0 {
            return Err(native_error(&error));
        }
        Ok(())
    }
    fn info(&self) -> VideoEncoderInfo {
        let text = |pointer| {
            unsafe { CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned()
        };
        let name = text(unsafe { vsm_av_encoder_name(self.0.as_ptr()) });
        let adapter = text(unsafe { vsm_av_encoder_adapter(self.0.as_ptr()) });
        let fallback = text(unsafe { vsm_av_encoder_fallback(self.0.as_ptr()) });
        VideoEncoderInfo {
            backend: "ffmpeg-lgpl",
            name,
            adapter: (!adapter.is_empty()).then_some(adapter),
            adapter_luid: None,
            fallback_reason: (!fallback.is_empty()).then_some(fallback),
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { vsm_av_close(self.0.as_ptr()) };
    }
}
pub fn preview(source: VideoSource) -> Result<Preview> {
    let latest: Latest = Arc::new(Mutex::new(None));
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (l, s, c) = (latest.clone(), status.clone(), cancel.clone());
    let (ready, waiting) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("vsm-pipewire-preview".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let mut source = Source::open(source)?;
                let frame = source.first()?;
                *s.lock().unwrap() = VideoStatus {
                    active: true,
                    width: frame.width,
                    height: frame.height,
                    frames: 1,
                    ..Default::default()
                };
                *l.lock().unwrap() = Some(frame);
                let _ = ready.send(Ok(()));
                while !c.load(Ordering::Relaxed) {
                    if let Some(frame) = source.next()? {
                        let mut status = s.lock().unwrap();
                        status.width = frame.width;
                        status.height = frame.height;
                        status.frames += 1;
                        *l.lock().unwrap() = Some(frame);
                    }
                }
                Ok(())
            })();
            let mut status = s.lock().unwrap();
            status.active = false;
            if let Err(error) = result {
                status.error = Some(format!("{error:#}"));
                let _ = ready.send(Err(error));
            }
        })?;
    if let Err(error) = waiting.recv().context("PipeWire preview worker exited")? {
        cancel.store(true, Ordering::Relaxed);
        let _ = worker.join();
        return Err(error);
    }
    Ok(Preview {
        latest,
        status,
        cancel,
        worker: Some(worker),
    })
}

#[derive(Default)]
struct AudioWriter {
    clock: AudioClock,
    written: u64,
    holdback_ns: i64,
    reset_on_gaps: bool,
    last_packet_end: Option<i64>,
    gaps: u64,
}
impl AudioWriter {
    fn silence_to(&mut self, encoder: &mut Encoder, end: u64) -> Result<()> {
        let zeros = [0.; 2048];
        while self.written < end {
            let count = (end - self.written).min(1024) as usize;
            encoder.audio(&zeros[..count * 2])?;
            self.written += count as u64;
        }
        Ok(())
    }
    fn pump(
        &mut self,
        encoder: &mut Encoder,
        queue: &AudioQueue,
        origin: i64,
        offset: i64,
        cutoff: Option<i64>,
    ) -> Result<()> {
        while let Some((at, count)) = queue.front_timing() {
            if count == 0 {
                queue.pop();
                continue;
            }
            let relative = audio_relative_time_ns(at, origin, offset)?;
            if cutoff.is_none()
                && !self
                    .clock
                    .due(relative, count, now_ns() - origin - self.holdback_ns)?
            {
                break;
            }
            let packet = queue.pop().unwrap();
            if packet.samples.is_empty() {
                continue;
            }
            if self.reset_on_gaps
                && self
                    .last_packet_end
                    .is_some_and(|end| (packet.at - end).abs() > 50_000_000)
            {
                self.clock = AudioClock::default();
                self.gaps += 1;
            }
            self.last_packet_end = Some(packet.at + count as i64 * 1_000_000_000 / 48000);
            let span = self.clock.advance(relative, count)?;
            let limit = cutoff.map(|end| ns_to_frames(end - origin).max(0) as u64);
            let Some(bounds) = audio_output_bounds(span, self.written, limit) else {
                continue;
            };
            ensure!(
                bounds.start.saturating_sub(self.written) <= 480_000,
                "Audio timestamp gap exceeds ten seconds"
            );
            self.silence_to(encoder, bounds.start)?;
            let start = self.written.max(bounds.start);
            let mut samples = Vec::with_capacity((bounds.end - start) as usize * 2);
            for frame in start..bounds.end {
                let position = ((frame as i64 - span.start) as f64 * count as f64
                    / (span.end - span.start).max(1) as f64)
                    .clamp(0., (count - 1) as f64);
                let index = position.floor() as usize;
                let next = (index + 1).min(count - 1);
                let fraction = (position - index as f64) as f32;
                for channel in 0..2 {
                    samples.push(
                        packet.samples[index * 2 + channel] * (1. - fraction)
                            + packet.samples[next * 2 + channel] * fraction,
                    );
                }
            }
            encoder.audio(&samples)?;
            self.written = bounds.end;
        }
        Ok(())
    }
}
pub fn start(path: &Path, config: VideoConfig) -> Result<Recorder> {
    let latest: Latest = Arc::new(Mutex::new(None));
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let queue = Arc::new(AudioQueue::default());
    let (l, s, q, path) = (
        latest.clone(),
        status.clone(),
        queue.clone(),
        path.to_owned(),
    );
    let (ready, waiting) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("vsm-linux-recording".into())
        .spawn(move || {
            let result = record(&path, config, &l, &s, &q, &ready);
            q.close();
            let mut status = s.lock().unwrap();
            status.active = false;
            if let Err(error) = &result {
                status.error = Some(format!("{error:#}"));
                let _ = ready.send(Err(format!("{error:#}")));
            }
            result
        })?;
    if let Err(error) = waiting.recv().context("Linux recorder worker exited")? {
        let _ = worker.join();
        bail!(error);
    }
    Ok(Recorder {
        sink: AudioSink { queue, status },
        latest,
        worker: Some(worker),
    })
}
fn record(
    path: &Path,
    config: VideoConfig,
    latest: &Latest,
    status: &Mutex<VideoStatus>,
    queue: &AudioQueue,
    ready: &mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<VideoReport> {
    let mut source = Source::open(config.source)?;
    let first = source.first()?;
    let (width, height) = (first.width, first.height);
    let mut encoder = Encoder::open(path, width, height, config.fps, config.bitrate)?;
    let encoder_info = encoder.info();
    let origin = if config.start_qpc_ns > 0 {
        config.start_qpc_ns
    } else {
        now_ns()
    };
    *latest.lock().unwrap() = Some(first.clone());
    *status.lock().unwrap() = VideoStatus {
        active: true,
        origin_qpc_ns: origin,
        width,
        height,
        encoder: Some(encoder_info.clone()),
        ..Default::default()
    };
    let _ = ready.send(Ok(()));
    let (mut first_acquired, mut last_acquired) = (first.qpc_ns, first.qpc_ns);
    let mut timeline = VideoTimeline::new(origin);
    let first_pts = timeline
        .acquired(first.qpc_ns, None)
        .context("Missing first video timestamp")?;
    let mut pending = (first.clone(), first_pts);
    let mut pacer = VideoPacer::default();
    let mut audio = AudioWriter::default();
    let mut frame_count = 0;
    let mut maximum = 0;
    let mut drain = None;
    let mut newest = None;
    loop {
        let mut cutoff = queue.stop();
        if cutoff.is_none() && status.lock().unwrap().error.is_some() {
            let end = reserve_video_cutoff(status, now_ns());
            queue.stop_at(end);
            cutoff = Some(end);
        }
        if cutoff.is_none_or(|end| now_ns() < end) {
            // Treat a format change as an ended source, so the frames already
            // encoded are finalized through the same cutoff/drain path. An
            // early return here would leave the MP4 without its trailer.
            let frame = source.next().and_then(|frame| {
                if let Some(frame) = &frame {
                    ensure!(
                        frame.width == width && frame.height == height,
                        "Sender dimensions changed during recording; start a new take"
                    );
                }
                Ok(frame)
            });
            match frame {
                Ok(Some(frame)) => {
                    *latest.lock().unwrap() = Some(frame.clone());
                    newest = Some(frame);
                }
                Ok(None) => {}
                Err(error) => {
                    status.lock().unwrap().error = Some(format!("{error:#}"));
                    let end = reserve_video_cutoff(status, now_ns());
                    queue.stop_at(end);
                    cutoff = Some(end);
                }
            }
            if pacer.due(origin, now_ns(), cutoff, config.fps).is_some()
                && let Some(frame) = newest.take()
                && let Some(pts) = timeline.acquired(frame.qpc_ns, cutoff)
            {
                let before = now_ns();
                encoder.video(&pending.0, pending.1, pts - pending.1)?;
                maximum = maximum.max((now_ns() - before) as u64);
                frame_count += 1;
                last_acquired = frame.qpc_ns;
                pending = (frame, pts);
            }
        }
        audio.pump(&mut encoder, queue, origin, config.audio_offset_ns, cutoff)?;
        {
            let mut s = status.lock().unwrap();
            let stats = queue.stats();
            s.frames = frame_count;
            s.audio_frames = audio.written;
            s.queued_audio_frames = stats.frames;
            s.peak_audio_queue_frames = stats.peak;
            s.skipped_frames = pacer.skipped;
            s.max_video_processing_ns = maximum;
            s.max_audio_jitter_frames = audio.clock.max_jitter_frames;
            s.audio_clock_adjustment_frames = audio.clock.adjusted_frames;
        }
        if let Some(cutoff) = cutoff.filter(|end| now_ns() >= *end) {
            let deadline = *drain.get_or_insert_with(|| {
                audio_drain_deadline_ns(now_ns(), cutoff, config.audio_offset_ns)
            });
            let end_audio = ns_to_frames(cutoff - origin).max(0) as u64;
            if audio.written >= end_audio || now_ns() >= deadline {
                audio.silence_to(&mut encoder, end_audio)?;
                let end_pts = ((cutoff - origin) / 100).max(1);
                if end_pts > pending.1 {
                    encoder.video(&pending.0, pending.1, end_pts - pending.1)?;
                    frame_count += 1;
                }
                encoder.finish()?;
                let warning = {
                    let mut status = status.lock().unwrap();
                    status.frames = frame_count;
                    status.audio_frames = audio.written;
                    status.error.clone()
                };
                if first_acquired <= 0 {
                    first_acquired = origin;
                }
                return Ok(VideoReport {
                    encoder: Some(encoder_info),
                    path: path.to_string_lossy().into_owned(),
                    width,
                    height,
                    fps: config.fps,
                    video_frames: frame_count,
                    audio_frames: audio.written,
                    repeated_frames: 0,
                    skipped_frames: pacer.skipped,
                    peak_audio_queue_frames: queue.stats().peak,
                    max_video_processing_ns: maximum,
                    max_audio_jitter_frames: audio.clock.max_jitter_frames,
                    audio_clock_adjustment_frames: audio.clock.adjusted_frames,
                    origin_qpc_ns: origin,
                    end_qpc_ns: cutoff,
                    audio_timestamp_basis: "capture CLOCK_MONOTONIC",
                    audio_offset_ns: config.audio_offset_ns,
                    video_timestamp_basis: "receiver acquisition CLOCK_MONOTONIC before readback",
                    first_video_acquired_qpc_ns: first_acquired,
                    last_video_acquired_qpc_ns: last_acquired,
                    video_codec: "H.264",
                    audio_codec: "AAC",
                    warning,
                });
            }
            queue.wait(Duration::from_millis(5));
        }
    }
}
pub(super) fn encode_mix(path: &Path, microphone: &Path, game: &Path, frames: u64) -> Result<()> {
    let mut encoder = Encoder::open(path, 0, 0, 0, 0)?;
    crate::decode::mix_recorded_audio(microphone, game, frames, |samples| encoder.audio(samples))?;
    encoder.finish()
}

pub fn prepare_audio(path: &Path) -> Result<AudioRecorder> {
    let status = Arc::new(Mutex::new(VideoStatus::default()));
    let queue = Arc::new(AudioQueue::default());
    let (s, q, path): (_, _, PathBuf) = (status.clone(), queue.clone(), path.to_owned());
    let (ready, waiting) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("vsm-linux-aac".into())
        .spawn(move || {
            let result = (|| -> Result<AudioReport> {
                let mut encoder = Encoder::open(&path, 0, 0, 0, 0)?;
                let _ = ready.send(Ok(()));
                let mut audio = AudioWriter {
                    holdback_ns: 1_000_000_000,
                    reset_on_gaps: true,
                    ..Default::default()
                };
                let mut drain = None;
                loop {
                    let (origin, error) = {
                        let s = s.lock().unwrap();
                        (s.origin_qpc_ns, s.error.clone())
                    };
                    ensure!(error.is_none(), "{}", error.unwrap_or_default());
                    if origin == 0 {
                        ensure!(q.stop().is_none(), "Audio recorder stopped before begin_at");
                        q.wait_until_due(Duration::from_millis(5));
                        continue;
                    }
                    let cutoff = q.stop();
                    audio.pump(&mut encoder, &q, origin, 0, cutoff)?;
                    if cutoff.is_none() && q.front_timing().is_none() {
                        let safe =
                            ns_to_frames(now_ns() - origin - audio.holdback_ns).max(0) as u64;
                        audio.silence_to(&mut encoder, safe)?;
                    }
                    if let Some(end) = cutoff {
                        let deadline =
                            *drain.get_or_insert_with(|| audio_drain_deadline_ns(now_ns(), end, 0));
                        let frames = ns_to_frames(end - origin).max(0) as u64;
                        if audio.written >= frames || now_ns() >= deadline {
                            audio.silence_to(&mut encoder, frames)?;
                            encoder.finish()?;
                            return Ok(AudioReport {
                                origin_qpc_ns: origin,
                                end_qpc_ns: end,
                                audio_frames: audio.written,
                                peak_audio_queue_frames: q.stats().peak,
                                max_audio_jitter_frames: audio.clock.max_jitter_frames,
                                audio_clock_adjustment_frames: audio.clock.adjusted_frames,
                                timestamp_gap_count: audio.gaps,
                                audio_codec: "AAC",
                            });
                        }
                    }
                    {
                        let mut status = s.lock().unwrap();
                        status.audio_frames = audio.written;
                    }
                    q.wait_until_due(Duration::from_millis(5));
                }
            })();
            q.close();
            let mut status = s.lock().unwrap();
            status.active = false;
            if let Err(error) = &result {
                status.error = Some(format!("{error:#}"));
                let _ = ready.send(Err(format!("{error:#}")));
            }
            result
        })?;
    if let Err(error) = waiting
        .recv()
        .context("Linux audio recorder worker exited")?
    {
        let _ = worker.join();
        bail!(error);
    }
    Ok(AudioRecorder {
        sink: AudioSink { queue, status },
        worker: Some(worker),
    })
}
