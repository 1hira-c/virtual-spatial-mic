//! Explicit native audio probe. Prefer a dedicated synthetic PipeWire source.
#[cfg(all(target_os = "linux", feature = "linux-native"))]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let args: Vec<_> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("game-mix") => {
            use std::sync::atomic::AtomicI64;
            use std::{fs::OpenOptions, io::Write, sync::Mutex};
            let prefix = args
                .get(2)
                .context("game-mix requires a fixture node-name prefix")?;
            ensure!(!prefix.is_empty(), "An explicit fixture prefix is required");
            let path = args
                .get(3)
                .context("game-mix requires a new raw f32 output path")?;
            let seconds: f64 = args.get(4).map_or(Ok(1.), |s| s.parse())?;
            ensure!((0.1..=30.).contains(&seconds), "Invalid duration");
            let file = Arc::new(Mutex::new(
                OpenOptions::new().create_new(true).write(true).open(path)?,
            ));
            let output = file.clone();
            let first = Arc::new(AtomicI64::new(0));
            let last = Arc::new(AtomicI64::new(0));
            let (begin, end) = (first.clone(), last.clone());
            let capture = vsm_live::game_audio::GameAudioCapture::start_scoped(
                Arc::new(move |samples, at| {
                    let previous = end.swap(at, Ordering::Relaxed);
                    ensure!(
                        at > 0 && at > previous,
                        "Game-audio capture timestamps went backwards: {previous} -> {at}"
                    );
                    let _ = begin.compare_exchange(0, at, Ordering::Relaxed, Ordering::Relaxed);
                    let mut file = output.lock().unwrap();
                    let bytes: Vec<u8> = samples
                        .iter()
                        .flat_map(|sample| sample.to_le_bytes())
                        .collect();
                    file.write_all(&bytes)?;
                    Ok(())
                }),
                prefix,
            )?;
            let mut observations = Vec::new();
            let began = std::time::Instant::now();
            while began.elapsed().as_secs_f64() < seconds {
                let status = capture.status();
                ensure!(!capture.failed(), "{status}");
                observations.push(serde_json::json!({"seconds":began.elapsed().as_secs_f64(),"streams":status["streams"]}));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let status = capture.status();
            ensure!(!capture.failed(), "{status}");
            drop(capture);
            file.lock().unwrap().flush()?;
            println!(
                "{}",
                serde_json::json!({"capture":status,"observations":observations,"path":path,
                "first_capture_qpc_ns":first.load(Ordering::Relaxed),"last_capture_qpc_ns":last.load(Ordering::Relaxed),"now_qpc_ns":vsm_live::clock::now_ns()})
            );
        }
        Some("capture") => {
            let endpoint = args
                .get(2)
                .context("capture requires an explicit endpoint")?;
            let mut frames = 0u64;
            let mut peak = 0f32;
            vsm_live::pipewire::capture(
                endpoint,
                vsm_live::clock::now_ns(),
                1.,
                &AtomicBool::new(false),
                |format| {
                    println!("format={format}");
                    Ok(())
                },
                |packet| {
                    ensure!(
                        packet.qpc_100ns > 0 && packet.audio.flags & 4 == 0,
                        "Missing capture clock"
                    );
                    frames += packet.audio.frames as u64;
                    for sample in packet.audio.samples {
                        peak = peak.max(sample.abs());
                    }
                    Ok(())
                },
            )?;
            println!("frames={frames} peak={peak}");
            ensure!(frames == 48000 && peak > 0.01, "No test tone received");
        }
        Some("monitor") => {
            let endpoint = args
                .get(2)
                .context("monitor requires an explicit output endpoint")?;
            let gate = Arc::new(AtomicBool::new(false));
            let monitor =
                vsm_live::monitor::Monitor::new_with_mute(endpoint.clone(), gate.clone())?;
            let origin = vsm_live::clock::now_ns();
            for first in (0..48000).step_by(480) {
                let at = origin + first as i64 * 1_000_000_000 / 48000 + 300_000_000;
                let samples: Vec<_> = (first..first + 480)
                    .flat_map(|n| {
                        let x = (std::f32::consts::TAU * 440. * n as f32 / 48000.).sin() * 0.1;
                        [x, x]
                    })
                    .collect();
                monitor.push(&samples, at)?;
                while vsm_live::clock::now_ns()
                    < origin + (first + 480) as i64 * 1_000_000_000 / 48000
                {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
            let status = monitor.status();
            println!("{status}");
            ensure!(
                status["ready"] == true
                    && status["error"] == ""
                    && status["delivered_frames"].as_u64().unwrap_or(0) > 45000,
                "Output failed: {status}"
            );
            gate.store(true, Ordering::Release);
            std::thread::sleep(std::time::Duration::from_millis(30));
            ensure!(
                monitor.status()["queued_frames"] == 0,
                "Mute did not flush delayed audio"
            );
        }
        Some("library-playback") => {
            use std::sync::{atomic::AtomicUsize, mpsc};
            use std::time::{Duration, Instant};
            let frames = Arc::new(AtomicUsize::new(0));
            let rendered = frames.clone();
            let (failed, errors) = mpsc::channel();
            let mut position = 0;
            let _output = vsm_live::playback::PlaybackOutput::start(
                move |samples| {
                    for frame in samples.chunks_exact_mut(2) {
                        let sample =
                            (std::f32::consts::TAU * 440. * position as f32 / 48000.).sin() * 0.2;
                        frame.fill(sample);
                        position += 1;
                    }
                    rendered.store(position, Ordering::Relaxed);
                },
                move |error| {
                    let _ = failed.send(error);
                },
            )?;
            let deadline = Instant::now() + Duration::from_secs(4);
            while frames.load(Ordering::Relaxed) < 48000 {
                match errors.recv_timeout(Duration::from_millis(10)) {
                    Ok(error) => anyhow::bail!("{error}"),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        anyhow::bail!("Library playback output stopped")
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                ensure!(
                    Instant::now() < deadline,
                    "Library playback output timed out"
                );
            }
        }
        _ => anyhow::bail!(
            "Usage: linux-audio-check capture <source-node-name> | monitor <sink-node-name> | game-mix <fixture-node-prefix> <new.f32> [seconds] | library-playback"
        ),
    }
    Ok(())
}
#[cfg(not(all(target_os = "linux", feature = "linux-native")))]
fn main() {
    eprintln!("Requires Linux and --features linux-native");
}
