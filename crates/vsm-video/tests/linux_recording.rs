//! Native codecs and timestamp boundaries; uses generated media only.
#![cfg(all(target_os = "linux", feature = "linux-native"))]
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use vsm_video::{
    AudioRecorder, Recorder, VideoConfig, VideoSource,
    decode::{DecodedFrame, Decoder},
    mp4_tracks, now_ns,
};
struct Root(PathBuf);
impl Root {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "vsm-linux-recording-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn decoded(path: &Path, stream: Option<&str>) -> Result<Vec<f32>> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(stream.into_iter().flat_map(|stream| ["-map", stream]))
        .args(["-vn", "-f", "f32le", "-acodec", "pcm_f32le", "-"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output
        .stdout
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect())
}
fn inspect(path: &Path) -> Result<serde_json::Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;
    ensure!(output.status.success(), "ffprobe failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}
fn recorder(path: &Path, offset: i64) -> Result<Recorder> {
    Recorder::start(
        path,
        VideoConfig {
            source: VideoSource::Synthetic {
                width: 128,
                height: 72,
            },
            fps: 30,
            bitrate: 500_000,
            start_qpc_ns: 0,
            audio_offset_ns: offset,
        },
    )
}
#[test]
#[ignore = "Requires a real GPU with H.264 encoding; run explicitly with VSM_VIDEO_ENCODER=vaapi or nvenc"]
fn native_hardware_encoder_produces_a_decodable_mp4() -> Result<()> {
    let root = Root::new()?;
    for (width, height) in [(640, 360), (1920, 1080)] {
        let path = root.0.join(format!("hardware-{width}x{height}.mp4"));
        let mut video = Recorder::start(
            &path,
            VideoConfig {
                source: VideoSource::Synthetic { width, height },
                fps: 30,
                bitrate: 3_000_000,
                start_qpc_ns: 0,
                audio_offset_ns: 0,
            },
        )?;
        thread::sleep(Duration::from_millis(350));
        let report = video.stop()?;
        let encoder = report.encoder.context("Missing encoder metadata")?;
        ensure!(
            encoder.name.ends_with("(hardware)"),
            "CPU fallback: {encoder:?}"
        );
        ensure!(
            encoder.fallback_reason.is_none(),
            "Unexpected fallback: {encoder:?}"
        );
        let metadata = inspect(&path)?;
        ensure!(metadata["streams"][0]["codec_name"] == "h264", "Not H.264");
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args(["-map", "0", "-f", "null", "-"])
            .output()?;
        ensure!(
            output.status.success(),
            "Hardware MP4 did not decode: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
#[test]
fn native_recording_defaults_to_the_mix_and_keeps_independent_audio_tracks() -> Result<()> {
    let root = Root::new()?;
    let primary = root.0.join("video.mp4");
    let sidecar = root.0.join("game.m4a");
    let combined = root.0.join("combined.mp4");
    let mut game = AudioRecorder::prepare(&sidecar)?;
    let mut video = recorder(&primary, 100_000_000)?;
    let origin = video.status().origin_qpc_ns;
    game.begin_at(origin)?;
    let mic_samples = [0.125, 0.].repeat(480);
    let game_samples = [0., -0.25].repeat(480);
    for first in (0..14400).step_by(480) {
        let at = origin + first * 1_000_000_000 / 48000;
        while now_ns() < at + 10_000_000 {
            thread::sleep(Duration::from_millis(1));
        }
        video.audio_sink().push(&mic_samples, at)?;
        game.audio_sink().push(&game_samples, at)?;
    }
    let cutoff = origin + 300_000_000;
    assert_eq!(video.request_stop_at(cutoff), cutoff);
    assert_eq!(video.request_stop_at(cutoff - 10_000_000), cutoff);
    game.request_stop_at(cutoff);
    let report = video.stop_at(cutoff)?;
    let audio = game.stop_at(cutoff)?;
    assert_eq!(report.audio_frames, 14400);
    assert_eq!(audio.audio_frames, 14400);
    assert_eq!(report.end_qpc_ns, audio.end_qpc_ns);
    let mix_error =
        mp4_tracks::add_audio_tracks_with_mix(&primary, &sidecar, &combined, audio.audio_frames)?;
    assert!(mix_error.is_none(), "{mix_error:?}");
    let metadata = inspect(&combined)?;
    let streams = metadata["streams"].as_array().unwrap();
    assert_eq!(
        streams.iter().filter(|s| s["codec_name"] == "h264").count(),
        1
    );
    let tracks: Vec<_> = streams
        .iter()
        .filter(|s| s["codec_name"] == "aac")
        .collect();
    assert_eq!(tracks.len(), 3);
    for (track, (name, default)) in
        tracks
            .iter()
            .zip([("VSM mix", 1), ("VSM microphone", 0), ("VRChat audio", 0)])
    {
        assert_eq!(track["tags"]["handler_name"], name);
        assert_eq!(track["disposition"]["default"], default);
    }
    let duration: f64 = metadata["format"]["duration"].as_str().unwrap().parse()?;
    ensure!(
        (duration - 0.3).abs() < 0.002,
        "Incorrect cutoff: {duration}"
    );
    let mix = decoded(&combined, None)?;
    assert_eq!(mix, decoded(&combined, Some("0:a:0"))?);
    let microphone = decoded(&primary, Some("0:a:0"))?;
    assert_eq!(microphone, decoded(&combined, Some("0:a:1"))?);
    assert_eq!(
        decoded(&sidecar, Some("0:a:0"))?,
        decoded(&combined, Some("0:a:2"))?
    );
    for (window, expected) in [(0.03..0.07, [0., -0.125]), (0.15..0.25, [0.0625, -0.125])] {
        let start = (window.start * 48000.) as usize * 2;
        let end = (window.end * 48000.) as usize * 2;
        for (channel, expected) in expected.into_iter().enumerate() {
            let mean = mix[start..end]
                .chunks_exact(2)
                .map(|frame| f64::from(frame[channel]))
                .sum::<f64>()
                / ((end - start) / 2) as f64;
            ensure!(
                (mean - expected).abs() < 0.015,
                "Wrong mix at {window:?}, channel {channel}: {mean}"
            );
        }
    }

    let native_audio = |path: &Path| -> Result<Vec<f32>> {
        let mut decoder = Decoder::open(path, true)?;
        let mut samples = Vec::new();
        while let Some(DecodedFrame::Audio { samples: block, .. }) = decoder.next_frame()? {
            samples.extend(block);
        }
        Ok(samples)
    };
    assert_eq!(native_audio(&combined)?, native_audio(&primary)?);
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&combined)
        .args(["-map", "0:v:0", "-f", "null", "-"])
        .output()?;
    ensure!(output.status.success(), "Video did not decode");
    Ok(())
}
#[test]
fn native_audio_offsets_shift_content_and_keep_the_same_stop_boundary() -> Result<()> {
    let root = Root::new()?;
    for offset in [-100_000_000, 0, 100_000_000] {
        let path = root.0.join(format!("offset-{offset}.mp4"));
        let mut video = recorder(&path, offset)?;
        let origin = video.status().origin_qpc_ns;
        video.request_stop_at(origin + 400_000_000);
        for first in (0..24000).step_by(480) {
            let at = origin + first * 1_000_000_000 / 48000;
            while now_ns() < at + 10_000_000 {
                thread::sleep(Duration::from_millis(1));
            }
            let level = if (4800..9600).contains(&first) {
                0.2
            } else {
                0.
            };
            video.audio_sink().push(&[level; 960], at)?;
        }
        let report = video.stop_at(origin + 400_000_000)?;
        ensure!(
            report.video_frames >= 7,
            "Future cutoff stopped video acquisition early"
        );
        assert_eq!(report.audio_frames, 19200);
        assert_eq!(report.end_qpc_ns, origin + 400_000_000);
        let samples = decoded(&path, Some("0:a:0"))?;
        let wanted = ((100_000_000 + offset) * 48000 / 1_000_000_000) as usize;
        let signal = &samples[(wanted + 960) * 2..(wanted + 2880) * 2];
        let mean = signal.iter().map(|x| *x as f64).sum::<f64>() / signal.len() as f64;
        ensure!(
            (mean - 0.2).abs() < 0.03,
            "Incorrect alignment for offset {offset}: {mean}"
        );
        if wanted >= 2400 {
            let silence = &samples[960..(wanted - 960) * 2];
            let peak = silence.iter().fold(0f32, |peak, x| peak.max(x.abs()));
            ensure!(
                peak < 0.03,
                "Positive offset leaked audio before its placement"
            );
        }
        let metadata = inspect(&path)?;
        let duration: f64 = metadata["format"]["duration"].as_str().unwrap().parse()?;
        ensure!(
            (duration - 0.4).abs() < 0.002,
            "Offset changed MP4 cutoff: {duration}"
        );
    }
    Ok(())
}

#[test]
fn game_audio_preserves_silent_intervals_and_holds_back_the_unsealed_tail() -> Result<()> {
    let root = Root::new()?;
    let path = root.0.join("game-gaps.m4a");
    let mut game = AudioRecorder::prepare(&path)?;
    let origin = now_ns();
    game.begin_at(origin)?;
    game.audio_sink().push(&[0.125; 9600], origin)?;
    game.audio_sink()
        .push(&[-0.25; 9600], origin + 250_000_000)?;
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        game.status().audio_frames,
        0,
        "Unsealed game audio committed before the one-second holdback"
    );
    let report = game.stop_at(origin + 350_000_000)?;
    assert_eq!(report.timestamp_gap_count, 1);
    assert_eq!(report.audio_frames, 16800);
    let samples = decoded(&path, Some("0:a:0"))?;
    let silent = &samples[7200 * 2..9600 * 2];
    let peak = silent
        .iter()
        .fold(0f32, |peak, sample| peak.max(sample.abs()));
    ensure!(
        peak < 0.02,
        "A silent interval was compressed into sample clock drift"
    );
    let later = &samples[13200 * 2..15600 * 2];
    let mean = later.iter().map(|sample| *sample as f64).sum::<f64>() / later.len() as f64;
    ensure!(
        (mean + 0.25).abs() < 0.025,
        "Game audio lost its absolute time: {mean}"
    );
    Ok(())
}

#[test]
fn late_first_video_frame_is_not_backdated_to_a_requested_origin() -> Result<()> {
    let root = Root::new()?;
    let path = root.0.join("late-first.mp4");
    let origin = now_ns() - 100_000_000;
    let mut video = Recorder::start(
        &path,
        VideoConfig {
            source: VideoSource::Synthetic {
                width: 128,
                height: 72,
            },
            fps: 30,
            bitrate: 500_000,
            start_qpc_ns: origin,
            audio_offset_ns: 0,
        },
    )?;
    thread::sleep(Duration::from_millis(90));
    let report = video.stop()?;
    let metadata = inspect(&path)?;
    let stream = metadata["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["codec_type"] == "video")
        .unwrap();
    let start: f64 = stream["start_time"].as_str().unwrap().parse()?;
    let acquired = (report.first_video_acquired_qpc_ns - origin) as f64 / 1e9;
    ensure!(
        start >= 0.09 && (start - acquired).abs() < 0.002,
        "First acquisition was backdated: stream {start}, acquired {acquired}"
    );
    Ok(())
}
