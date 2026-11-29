#[cfg(windows)]
#[path = "support/spout_sender.rs"]
mod spout_sender;
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::{
        io::Write,
        path::Path,
        thread,
        time::{Duration, Instant},
    };
    use vsm_video::{Recorder, VideoConfig, VideoSource};
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("senders") => {
            for sender in vsm_video::list_senders()? {
                println!(
                    "{} {}×{} format={} active={}",
                    sender.name, sender.width, sender.height, sender.format, sender.active
                );
            }
        }
        Some("inspect") => {
            let path = Path::new(args.get(2).ok_or_else(|| anyhow::anyhow!("Missing path"))?);
            let (width, height, rate, channels) = vsm_video::inspect(path)?;
            println!(
                "H.264 {width}×{height}; AAC {rate} Hz {channels} channels; bytes={}",
                std::fs::metadata(path)?.len()
            );
        }
        Some("decode-check") => {
            let path = Path::new(args.get(2).ok_or_else(|| anyhow::anyhow!("Missing path"))?);
            let report = vsm_video::decode_check(path)?;
            println!("{report:?}");
        }
        Some("spout-sender") => {
            let seconds: u64 = args.get(2).map_or(Ok(30), |s| s.parse())?;
            let sender = spout_sender::RunningSender::start()?;
            println!("sender={} duration_seconds={seconds}", sender.name);
            thread::sleep(Duration::from_secs(seconds));
        }
        Some(
            mode @ ("record-synthetic" | "record-auto" | "record-spout-test" | "record-spout-drop"
            | "record-vrchat" | "record-benchmark"),
        ) => {
            let path = Path::new(args.get(2).ok_or_else(|| anyhow::anyhow!("Missing path"))?);
            let seconds: f64 = args.get(3).map_or(Ok(5.), |s| s.parse())?;
            anyhow::ensure!(
                (1.0..=3600.0).contains(&seconds),
                "Duration must be 1–3600 seconds"
            );
            let fps: u32 = args.get(4).map_or(Ok(30), |s| s.parse())?;
            let bitrate: u32 = args.get(5).map_or(Ok(3_000_000), |s| s.parse())?;
            anyhow::ensure!((1..=60).contains(&fps), "Frame rate must be 1–60 fps");
            let sender = if mode.starts_with("record-spout-") {
                Some(spout_sender::RunningSender::start()?)
            } else {
                None
            };
            // Developer stop/finalization check: real camera, generated test
            // tones only. This path never opens a microphone or loopback device.
            let source = if mode == "record-vrchat" {
                let sender = vsm_video::list_senders()?
                    .into_iter()
                    .find(|sender| {
                        sender.active
                            && (sender.name.to_ascii_lowercase().starts_with("vrcsender")
                                || sender.name.to_ascii_lowercase().contains("vrchat"))
                    })
                    .ok_or_else(|| anyhow::anyhow!("VRChat Spout sender is not available"))?;
                println!(
                    "Using VRChat camera {} ({}x{})",
                    sender.name, sender.width, sender.height
                );
                VideoSource::Spout {
                    sender_name: sender.name,
                }
            } else if let Some(sender) = &sender {
                VideoSource::Spout {
                    sender_name: sender.name.clone(),
                }
            } else {
                let (width, height) = if mode == "record-benchmark" {
                    (1920, 1080)
                } else {
                    (640, 360)
                };
                VideoSource::Synthetic { width, height }
            };
            let requested_origin =
                if matches!(mode, "record-auto" | "record-vrchat" | "record-benchmark") {
                    0
                } else {
                    vsm_video::now_ns()
                };
            let encoding_started = Instant::now();
            let mut recorder = Recorder::start(
                path,
                VideoConfig {
                    source,
                    fps,
                    bitrate,
                    start_qpc_ns: requested_origin,
                    audio_offset_ns: 0,
                },
            )?;
            let origin = recorder.status().origin_qpc_ns;
            println!("encoder_selected={:?}", recorder.status().encoder);
            std::io::stdout().flush()?;
            let sender = if mode == "record-spout-drop" {
                let sender = sender.unwrap();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(2));
                    drop(sender);
                });
                None
            } else {
                sender
            };
            let sink = recorder.audio_sink();
            let limit = (seconds * 48000.) as usize;
            let producer = thread::spawn(move || -> anyhow::Result<()> {
                let mut first = 0;
                while first < limit {
                    let count = 256.min(limit - first);
                    let mut samples = Vec::with_capacity(count * 2);
                    for frame in first..first + count {
                        let t = frame as f64 / 48000.;
                        samples.push((t * 440. * std::f64::consts::TAU).sin() as f32 * 0.12);
                        samples.push((t * 660. * std::f64::consts::TAU).sin() as f32 * 0.12);
                    }
                    let source_ns = origin + first as i64 * 1_000_000_000 / 48000;
                    // Simulate the engine's 100 ms processing delay and preserve source time.
                    while vsm_video::now_ns() < source_ns + 100_000_000 {
                        thread::sleep(Duration::from_millis(1));
                    }
                    sink.push(&samples, source_ns)?;
                    first += count;
                }
                Ok(())
            });
            let cutoff = origin + (seconds * 1e9) as i64;
            recorder.request_stop_at(cutoff);
            // Long-running developer checks expose progress without an IPC
            // server, microphone, or extra product setting.
            if seconds >= 120. {
                while vsm_video::now_ns() < cutoff && recorder.status().active {
                    let remaining = (cutoff - vsm_video::now_ns()).max(0) as u64;
                    thread::sleep(Duration::from_nanos(remaining.min(30_000_000_000)));
                    println!("recording_progress={:?}", recorder.status());
                    std::io::stdout().flush()?;
                }
            }
            let report = recorder.stop_at(cutoff)?;
            println!(
                "encoding_finished_seconds={:.3}",
                encoding_started.elapsed().as_secs_f64()
            );
            std::io::stdout().flush()?;
            producer
                .join()
                .map_err(|_| anyhow::anyhow!("Audio fixture producer panicked"))??;
            if mode == "record-spout-drop" {
                anyhow::ensure!(
                    report.warning.is_some(),
                    "Sender loss did not produce a saved warning report"
                );
                anyhow::ensure!(
                    report.video_frames <= (seconds * fps as f64).ceil() as u64,
                    "Sender-loss recording exceeded cutoff"
                );
            } else {
                anyhow::ensure!(
                    report.video_frames > 0
                        && report.video_frames <= (seconds * fps as f64).ceil() as u64,
                    "VFR video frame count exceeds its work budget"
                );
                anyhow::ensure!(
                    report.audio_frames == limit as u64,
                    "Delayed audio tail was not fully saved"
                );
            }
            if mode != "record-spout-drop" {
                let decoded = vsm_video::decode_check(path)?;
                // Real camera acquisition is VFR. The Windows MP4 sink uses
                // a 30 kHz video timebase, so allow one media tick plus 100 ns
                // conversion rounding; synthetic fixtures retain exact checks.
                let tolerance = if matches!(mode, "record-vrchat" | "record-benchmark") {
                    (10_000_000i64 + 30_000 - 1) / 30_000 + 2
                } else {
                    1
                };
                anyhow::ensure!(
                    (decoded.video_end_100ns - (seconds * 10_000_000.) as i64).abs() <= tolerance,
                    "Video sample durations exceed the cutoff rounding tolerance: {decoded:?}"
                );
                anyhow::ensure!(
                    report.last_video_acquired_qpc_ns < report.end_qpc_ns,
                    "A frame acquired after stop was saved"
                );
            }
            println!(
                "saved={} frames={} audio_frames={} repeat={} dimensions={}×{}",
                report.path,
                report.video_frames,
                report.audio_frames,
                report.repeated_frames,
                report.width,
                report.height
            );
            println!("recorder_report={report:?}");
            let info = vsm_video::inspect(path)?;
            println!("inspect={info:?}");
            println!("warning={:?}", report.warning);
            drop(sender);
        }
        _ => anyhow::bail!(
            "Usage: video-check senders | inspect <mp4> | decode-check <mp4> | record-synthetic <mp4> [seconds] | record-auto <mp4> [seconds] | record-spout-test <mp4> [seconds] | record-spout-drop <mp4> [seconds] | record-vrchat <mp4> [seconds] [fps] [bitrate] | record-benchmark <mp4> [seconds] [fps] [bitrate] | spout-sender [seconds]"
        ),
    }
    Ok(())
}
#[cfg(not(windows))]
fn main() {
    eprintln!("video-check requires Windows");
}
