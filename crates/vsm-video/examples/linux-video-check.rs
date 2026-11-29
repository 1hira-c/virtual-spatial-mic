//! Native Linux smoke checks. Generates tones; never opens a microphone.
#[cfg(all(target_os = "linux", feature = "linux-native"))]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{
        path::Path,
        thread,
        time::{Duration, Instant},
    };
    use vsm_video::{Preview, Recorder, VideoConfig, VideoSource, list_senders, now_ns};
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("senders") => println!("{}", serde_json::to_string_pretty(&list_senders()?)?),
        Some("preview") => {
            let sender = args.get(1).context("preview requires a sender name")?;
            let seconds: f64 = args.get(2).map_or(Ok(3.), |v| v.parse())?;
            ensure!((0.1..=3600.).contains(&seconds), "Invalid duration");
            let preview = Preview::open(VideoSource::Spout {
                sender_name: sender.clone(),
            })?;
            let started = Instant::now();
            let (mut last, mut changes, mut previous) = (0, 0, None);
            while started.elapsed().as_secs_f64() < seconds {
                let status = preview.status();
                ensure!(status.active, "{:?}", status.error);
                if let Some(frame) = preview.latest_frame() {
                    if frame.qpc_ns != last {
                        last = frame.qpc_ns;
                        let hash = frame.bgra.iter().step_by(97).fold(0u64, |sum, byte| {
                            sum.wrapping_mul(31).wrapping_add(*byte as u64)
                        });
                        if previous.is_some_and(|p| p != hash) {
                            changes += 1;
                        }
                        previous = Some(hash);
                        if let Some(path) = args.get(3) {
                            let mut ppm =
                                format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
                            for pixel in frame.bgra.chunks_exact(4) {
                                ppm.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
                            }
                            std::fs::write(path, ppm)?;
                        }
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            println!(
                "status={} pixel_changes={changes}",
                serde_json::to_string(&preview.status())?
            );
            ensure!(last > 0, "No real frame received");
        }
        Some("handoff") => {
            let path = Path::new(args.get(1).context("handoff requires a new output path")?);
            let name = args.get(2).context("handoff requires a sender name")?;
            let source = VideoSource::Spout {
                sender_name: name.clone(),
            };
            let preview = Preview::open(source.clone())?;
            let mut recorder = Recorder::start(
                path,
                VideoConfig {
                    source,
                    fps: 30,
                    bitrate: 3_000_000,
                    start_qpc_ns: 0,
                    audio_offset_ns: 0,
                },
            )?;
            drop(preview);
            thread::sleep(Duration::from_secs(1));
            let status = recorder.status();
            ensure!(
                status.active && status.error.is_none(),
                "Preview shutdown invalidated recording: {:?}",
                status.error
            );
            let report = recorder.stop()?;
            ensure!(
                report.video_frames > 15 && report.warning.is_none(),
                "Handoff lost the video stream"
            );
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Some("record") => {
            let path = Path::new(args.get(1).context("record requires a new output path")?);
            let seconds: f64 = args.get(2).map_or(Ok(3.), |v| v.parse())?;
            ensure!((0.1..=3600.).contains(&seconds), "Invalid duration");
            let source = args.get(3).map_or(
                VideoSource::Synthetic {
                    width: 640,
                    height: 360,
                },
                |sender| VideoSource::Spout {
                    sender_name: sender.clone(),
                },
            );
            let mut recorder = Recorder::start(
                path,
                VideoConfig {
                    source,
                    fps: 30,
                    bitrate: args.get(5).map_or(Ok(3_000_000u32), |v| v.parse())?,
                    start_qpc_ns: 0,
                    audio_offset_ns: args.get(4).map_or(Ok(0i64), |v| v.parse())? * 1_000_000,
                },
            )?;
            let origin = recorder.status().origin_qpc_ns;
            let count = (seconds * 48000.).round() as u64;
            for first in (0..count).step_by(480) {
                let frames = (count - first).min(480);
                let at = origin + (first * 1_000_000_000 / 48000) as i64;
                while now_ns() < at + 10_000_000 {
                    thread::sleep(Duration::from_millis(1));
                }
                let samples: Vec<f32> = (first..first + frames)
                    .flat_map(|n| {
                        let tone =
                            (std::f64::consts::TAU * 440. * n as f64 / 48000.).sin() as f32 * 0.1;
                        [tone, tone]
                    })
                    .collect();
                recorder.audio_sink().push(&samples, at)?;
            }
            let cutoff = origin + (count * 1_000_000_000 / 48000) as i64;
            println!(
                "{}",
                serde_json::to_string_pretty(&recorder.stop_at(cutoff)?)?
            );
        }
        _ => anyhow::bail!(
            "Usage: linux-video-check senders | preview <sender> [seconds] [frame.ppm] | record <new.mp4> [seconds] [sender] [audio_offset_ms] [bitrate] | handoff <new.mp4> <sender>"
        ),
    }
    Ok(())
}
#[cfg(not(all(target_os = "linux", feature = "linux-native")))]
fn main() {
    eprintln!("Requires Linux and --features linux-native");
}
