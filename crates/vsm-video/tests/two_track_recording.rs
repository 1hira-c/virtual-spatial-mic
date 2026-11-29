//! Hardware-free native H.264/AAC recording, remux, and independent track decoding.
#![cfg(windows)]

use anyhow::{Context, Result, ensure};
use std::{
    f64::consts::TAU,
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vsm_video::{AudioRecorder, Recorder, VideoConfig, VideoSource, mp4_tracks, now_ns};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    },
    core::PCWSTR,
};

const RATE: u64 = 48_000;
const BLOCK: u64 = 480;

struct TestRoot(PathBuf);
impl TestRoot {
    fn new(label: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "vsm-two-track-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct NativeRuntime;
impl NativeRuntime {
    fn open() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(error.into());
            }
        }
        Ok(Self)
    }
}
impl Drop for NativeRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

fn reader(path: &Path) -> Result<IMFSourceReader> {
    let filename: Vec<_> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    unsafe {
        Ok(MFCreateSourceReaderFromURL(
            PCWSTR(filename.as_ptr()),
            None,
        )?)
    }
}

fn stream_indices(path: &Path) -> Result<(Vec<u32>, Vec<u32>)> {
    let source = reader(path)?;
    let mut video = Vec::new();
    let mut audio = Vec::new();
    unsafe {
        for index in 0..16 {
            let media = match source.GetNativeMediaType(index, 0) {
                Ok(media) => media,
                Err(error) if error.code() == MF_E_INVALIDSTREAMNUMBER => {
                    return Ok((video, audio));
                }
                Err(error) => return Err(error.into()),
            };
            let kind = media.GetGUID(&MF_MT_MAJOR_TYPE)?;
            if kind == MFMediaType_Video {
                ensure!(
                    media.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264,
                    "native video is not H.264"
                );
                video.push(index);
            } else if kind == MFMediaType_Audio {
                ensure!(
                    media.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_AAC,
                    "native audio is not AAC"
                );
                audio.push(index);
            } else {
                anyhow::bail!("Unexpected native stream {index}");
            }
        }
    }
    anyhow::bail!("Fixture unexpectedly contains 16 or more streams")
}

#[derive(Debug)]
struct DecodedAudio {
    left: Vec<f32>,
    first_100ns: i64,
    end_100ns: i64,
}

fn decode_audio(path: &Path, stream: u32) -> Result<DecodedAudio> {
    let source = reader(path)?;
    let mut result = DecodedAudio {
        left: Vec::new(),
        first_100ns: 0,
        end_100ns: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    unsafe {
        source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        source.SetStreamSelection(stream, true)?;
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        media.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        source.SetCurrentMediaType(stream, None, &media)?;
        for _ in 0..4096 {
            ensure!(Instant::now() < deadline, "native audio decode timed out");
            let mut flags = 0;
            let mut time = 0;
            let mut sample = None;
            source.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )?;
            ensure!(
                flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0,
                "native audio decoder reported failure"
            );
            if let Some(sample) = sample {
                if result.left.is_empty() {
                    result.first_100ns = time;
                }
                result.end_100ns = time + sample.GetSampleDuration()?;
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut pointer = std::ptr::null_mut();
                let mut length = 0;
                buffer.Lock(&mut pointer, None, Some(&mut length))?;
                let copied = (|| -> Result<()> {
                    ensure!(
                        length % 4 == 0 && (length == 0 || !pointer.is_null()),
                        "invalid stereo PCM buffer"
                    );
                    ensure!(
                        result.left.len() + length as usize / 4 <= RATE as usize * 4,
                        "decode exceeded fixture size bound"
                    );
                    if length != 0 {
                        for frame in
                            std::slice::from_raw_parts(pointer, length as usize).chunks_exact(4)
                        {
                            result
                                .left
                                .push(i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32768.);
                        }
                    }
                    Ok(())
                })();
                buffer.Unlock()?;
                copied?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(result);
            }
        }
    }
    anyhow::bail!("native audio decoder did not reach EOF")
}

fn wait_until(at: i64) {
    while now_ns() < at {
        thread::sleep(Duration::from_millis(1));
    }
}

fn at_frame(origin: i64, frame: u64) -> i64 {
    origin + (frame * 1_000_000_000 / RATE) as i64
}

fn tone(first: u64, frequency: f64, amplitude: f64) -> Vec<f32> {
    (first..first + BLOCK)
        .flat_map(|frame| {
            let value = (amplitude * (TAU * frequency * frame as f64 / RATE as f64).sin()) as f32;
            [value, value]
        })
        .collect()
}

fn window(audio: &DecodedAudio, first: f64, end: f64) -> Result<&[f32]> {
    audio
        .left
        .get((first * RATE as f64) as usize..(end * RATE as f64) as usize)
        .context("decoded audio does not cover analysis window")
}

fn rms(samples: &[f32]) -> f64 {
    (samples.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
}

fn tone_amplitude(samples: &[f32], frequency: f64) -> f64 {
    let (sin, cos) = samples
        .iter()
        .enumerate()
        .fold((0., 0.), |(sin, cos), (i, value)| {
            let phase = TAU * frequency * i as f64 / RATE as f64;
            (
                sin + f64::from(*value) * phase.sin(),
                cos + f64::from(*value) * phase.cos(),
            )
        });
    2. * sin.hypot(cos) / samples.len() as f64
}

fn check_library_audio(path: &Path, expected_hz: f64, other_hz: f64) -> Result<()> {
    use vsm_video::decode::{DecodedFrame, Decoder};
    let mut decoder = Decoder::open(path, true)?;
    decoder.seek(0.25)?;
    let mut left = Vec::new();
    while left.len() < RATE as usize / 2 {
        let Some(DecodedFrame::Audio { samples, .. }) = decoder.next_frame()? else {
            anyhow::bail!("Library playback ended before the tone could be measured");
        };
        left.extend(samples.chunks_exact(2).map(|frame| frame[0]));
    }
    let expected = tone_amplitude(&left, expected_hz);
    let other = tone_amplitude(&left, other_hz);
    ensure!(
        expected > 0.07 && other < 0.01,
        "Library playback of {}: {expected_hz} Hz = {expected:.5}, {other_hz} Hz = {other:.5}",
        path.display()
    );
    Ok(())
}

fn storage_size(root: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        bytes += entry.metadata()?.len();
    }
    Ok(bytes)
}

#[test]
fn two_native_aac_tracks_keep_the_common_clock_and_decode_independently() -> Result<()> {
    let _native = NativeRuntime::open()?;
    let root = TestRoot::new("tones")?;
    let primary_path = root.0.join("video-microphone.mp4");
    let game_path = root.0.join("game.m4a");
    let combined_path = root.0.join("two-tracks.mp4");
    let mut game = AudioRecorder::prepare(&game_path)?;
    let mut primary = Recorder::start(
        &primary_path,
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
    let origin = primary.status().origin_qpc_ns;
    game.begin_at(origin)?;
    let mic_sink = primary.audio_sink();
    let game_sink = game.audio_sink();
    let frames = RATE * 2;
    let cutoff = at_frame(origin, frames);
    for first in (0..frames).step_by(BLOCK as usize) {
        wait_until(at_frame(origin, first + BLOCK));
        mic_sink.push(&tone(first, 440., 0.2), at_frame(origin, first))?;
        game_sink.push(&tone(first, 997., 0.12), at_frame(origin, first))?;
    }
    game.request_stop_at(cutoff);
    let video_report = primary.stop_at(cutoff)?;
    let game_report = game.stop_at(cutoff)?;
    ensure!(
        video_report.origin_qpc_ns == origin && game_report.origin_qpc_ns == origin,
        "recording origins differ"
    );
    ensure!(
        video_report.end_qpc_ns == cutoff && game_report.end_qpc_ns == cutoff,
        "recording cutoffs differ"
    );
    ensure!(
        video_report.audio_frames == frames && game_report.audio_frames == frames,
        "encoded sample counts differ"
    );
    ensure!(
        game_report.timestamp_gap_count == 0,
        "continuous game packets were treated as gaps"
    );
    mp4_tracks::add_audio_track(&primary_path, &game_path, &combined_path)?;
    let (video_streams, audio_streams) = stream_indices(&combined_path)?;
    ensure!(
        video_streams.len() == 1 && audio_streams.len() == 2,
        "expected one H.264 and two AAC tracks"
    );
    let audio0 = decode_audio(&combined_path, audio_streams[0])?;
    let audio1 = decode_audio(&combined_path, audio_streams[1])?;
    // Source Reader stream indices need not match MP4 trak order.
    let first_is_mic = tone_amplitude(window(&audio0, 0.25, 1.25)?, 440.)
        > tone_amplitude(window(&audio0, 0.25, 1.25)?, 997.);
    let (mic, game, mic_index, game_index) = if first_is_mic {
        (audio0, audio1, audio_streams[0], audio_streams[1])
    } else {
        (audio1, audio0, audio_streams[1], audio_streams[0])
    };
    let defaults = reader(&combined_path)?;
    let mut selected_audio = Vec::new();
    unsafe {
        for index in &audio_streams {
            if defaults.GetStreamSelection(*index)?.as_bool() {
                selected_audio.push(*index);
            }
        }
        eprintln!(
            "Native default selected audio={selected_audio:?}, microphone={mic_index}, game={game_index}; FIRST_AUDIO selected={}",
            defaults
                .GetStreamSelection(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32)?
                .as_bool()
        );
    }
    for audio in [&mic, &game] {
        // AAC may expose one padded final packet; the recording report is exact.
        ensure!(
            (frames..=frames + 2048).contains(&(audio.left.len() as u64)),
            "unexpected decoded sample count: {} (first={}, end={})",
            audio.left.len(),
            audio.first_100ns,
            audio.end_100ns
        );
        ensure!(
            (audio.end_100ns - 20_000_000).abs() <= 500_000,
            "decoded end drifted from two seconds"
        );
    }
    ensure!(
        (mic.first_100ns - game.first_100ns).abs() <= 1,
        "AAC tracks begin on different native timelines"
    );
    ensure!(
        (mic.end_100ns - game.end_100ns).abs() <= 1,
        "AAC tracks end on different native timelines"
    );
    let mic_window = window(&mic, 0.25, 1.25)?;
    let game_window = window(&game, 0.25, 1.25)?;
    let (_, primary_audio) = stream_indices(&primary_path)?;
    let original_mic = decode_audio(&primary_path, primary_audio[0])?;
    let original_window = window(&original_mic, 0.25, 1.25)?;
    eprintln!(
        "primary audio stream {}: frames={} first={} end={} 440Hz={:.6} 997Hz={:.6} RMS={:.6}",
        primary_audio[0],
        original_mic.left.len(),
        original_mic.first_100ns,
        original_mic.end_100ns,
        tone_amplitude(original_window, 440.),
        tone_amplitude(original_window, 997.),
        rms(original_window)
    );
    eprintln!(
        "combined audio streams {audio_streams:?}; microphone index {mic_index}: frames={} first={} end={} 440Hz={:.6} 997Hz={:.6} RMS={:.6}",
        mic.left.len(),
        mic.first_100ns,
        mic.end_100ns,
        tone_amplitude(mic_window, 440.),
        tone_amplitude(mic_window, 997.),
        rms(mic_window)
    );
    eprintln!(
        "combined game index {game_index}: frames={} first={} end={} 440Hz={:.6} 997Hz={:.6} RMS={:.6}",
        game.left.len(),
        game.first_100ns,
        game.end_100ns,
        tone_amplitude(game_window, 440.),
        tone_amplitude(game_window, 997.),
        rms(game_window)
    );
    ensure!(
        tone_amplitude(mic_window, 440.) > 0.12 && tone_amplitude(mic_window, 997.) < 0.01,
        "microphone track contains the wrong tone"
    );
    ensure!(
        tone_amplitude(game_window, 997.) > 0.07 && tone_amplitude(game_window, 440.) < 0.01,
        "game track contains the wrong tone"
    );
    ensure!(
        rms(mic_window) > 0.08 && rms(game_window) > 0.04,
        "decoded tracks are unexpectedly silent"
    );
    ensure!(
        mic.left == original_mic.left,
        "remux changed decoded microphone samples"
    );
    let (_, sidecar_audio) = stream_indices(&game_path)?;
    ensure!(
        game.left == decode_audio(&game_path, sidecar_audio[0])?.left,
        "remux changed decoded game samples"
    );
    check_library_audio(&primary_path, 440., 997.)?;
    check_library_audio(&game_path, 997., 440.)?;
    check_library_audio(&combined_path, 440., 997.)?;
    let mixed_path = root.0.join("mixed.mp4");
    let mix_error =
        mp4_tracks::add_audio_tracks_with_mix(&primary_path, &game_path, &mixed_path, frames)?;
    ensure!(mix_error.is_none(), "Mix encoding failed: {mix_error:?}");
    let (_, mixed_streams) = stream_indices(&mixed_path)?;
    assert_eq!(mixed_streams.len(), 3);
    let mut mix_count = 0;
    for stream in mixed_streams {
        let decoded = decode_audio(&mixed_path, stream)?;
        let samples = window(&decoded, 0.25, 1.25)?;
        if tone_amplitude(samples, 440.) > 0.06 && tone_amplitude(samples, 997.) > 0.035 {
            mix_count += 1;
        }
    }
    assert_eq!(mix_count, 1);
    check_library_audio(&mixed_path, 440., 997.)?;
    // Source Reader selects its first audio processing stream independently of
    // presentation flags. Actual HTML video default-track playback is a separate
    // browser check; the MP4 unit test verifies microphone/game enabled flags.
    let decoded = vsm_video::decode_check(&combined_path)?;
    ensure!(
        decoded.video_frames > 0 && decoded.video_changed_frames > 0,
        "remux damaged H.264 playback"
    );
    ensure!(
        primary_path.is_file() && game_path.is_file(),
        "remux removed a source file"
    );
    ensure!(
        storage_size(&root.0)? < 40 * 1024 * 1024,
        "native fixture exceeded 40 MiB"
    );
    if let Some(export) = std::env::var_os("VSM_NATIVE_TRACK_FIXTURE_EXPORT") {
        let export = PathBuf::from(export);
        fs::create_dir_all(&export)?;
        fs::copy(&combined_path, export.join("two-tracks.mp4"))?;
        fs::copy(&game_path, export.join("game.m4a"))?;
        eprintln!(
            "Native synthetic two-track fixture exported to {}",
            export.display()
        );
    }
    Ok(())
}

#[test]
fn audio_sidecar_preserves_idle_gaps_and_a_retrospective_source_ended_cutoff() -> Result<()> {
    let _native = NativeRuntime::open()?;
    let root = TestRoot::new("gaps")?;
    let path = root.0.join("game.m4a");
    let mut game = AudioRecorder::prepare(&path)?;
    let origin = now_ns();
    game.begin_at(origin)?;
    let sink = game.audio_sink();
    for first in (0..RATE * 2).step_by(BLOCK as usize) {
        wait_until(at_frame(origin, first + BLOCK));
        let seconds = first as f64 / RATE as f64;
        if (0.1..0.4).contains(&seconds) || (0.9..1.3).contains(&seconds) {
            sink.push(&tone(first, 997., 0.12), at_frame(origin, first))?;
        }
    }
    // Model the OFF debounce: the source stopped at 1.6s, confirmed at 2.1s.
    wait_until(origin + 2_100_000_000);
    let cutoff = origin + 1_600_000_000;
    game.request_stop_at(cutoff);
    let report = game.stop_at(cutoff)?;
    ensure!(
        report.origin_qpc_ns == origin
            && report.end_qpc_ns == cutoff
            && report.audio_frames == 76_800,
        "sidecar failed to retain the exact source-ended cutoff: {report:?}"
    );
    ensure!(
        report.timestamp_gap_count == 1,
        "idle gap was not distinguished from clock drift"
    );
    let (video, audio) = stream_indices(&path)?;
    ensure!(
        video.is_empty() && audio.len() == 1,
        "audio-only sidecar has unexpected streams"
    );
    let decoded = decode_audio(&path, audio[0])?;
    ensure!(
        rms(window(&decoded, 0., 0.06)?) < 0.005,
        "leading silence was lost"
    );
    ensure!(
        rms(window(&decoded, 0.2, 0.35)?) > 0.04,
        "first rendered segment was lost"
    );
    ensure!(
        rms(window(&decoded, 0.5, 0.8)?) < 0.005,
        "non-rendering interval was compressed or filled with old audio"
    );
    ensure!(
        rms(window(&decoded, 1.0, 1.2)?) > 0.04,
        "resumed rendered segment moved to the gap"
    );
    ensure!(
        rms(window(&decoded, 1.45, 1.55)?) < 0.005,
        "trailing silence was lost"
    );
    ensure!(
        (decoded.end_100ns - 16_000_000).abs() <= 500_000,
        "decoded sidecar extended to confirmation time"
    );
    ensure!(
        storage_size(&root.0)? < 40 * 1024 * 1024,
        "native fixture exceeded 40 MiB"
    );
    Ok(())
}
