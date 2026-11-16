#[path = "../../vsm-core/tests/common/mod.rs"]
mod common;
use anyhow::Result;
use serde_json::json;
use std::{path::Path, sync::Arc};
use vsm_core::{processor::AudioPacket, session, wave};
use vsm_live::{capture::CapturedPacket, clock, ring::Ring};

#[test]
fn preroll_accepts_signed_first_audio_timestamps() -> Result<()> {
    // 100 ns capture-clock quantization can put the first packet just before
    // the engine origin. A valid negative timestamp is not an absent packet.
    for save_raw in [false, true] {
        for (first, flags) in [
            (-99, 0),
            (-58, 0),
            (-1, 0),
            (0, 0),
            (100, 0),
            (-10_000_000, 4),
            (100, 4),
        ] {
            let root = common::output("signed-preroll");
            let origin = clock::now_ns();
            let mut ring = Ring::new(
                json!({"output_root":root,"save_raw":save_raw,"preroll_seconds":1.5}),
                origin,
                Arc::new(|_| {}),
            )?;
            ring.format(json!({"sample_rate_hz":48000,"channels":2}));
            ring.audio(
                &CapturedPacket {
                    audio: AudioPacket {
                        samples: vec![0.; 960],
                        frames: 480,
                        channels: 2,
                        flags,
                        device: 0,
                        file: 0,
                        time: first,
                    },
                    qpc_100ns: 0,
                    receive_ticks: clock::ticks(),
                },
                0,
            )?;
            ring.command(json!({"event":"recording_started","source":"studio","qpc_ns":origin + 1_000_000_000}))?;
            ring.finish("test_finished");
            let rows = session::list(&root)?;
            assert_eq!(rows.as_array().unwrap().len(), 1);
            let take = Path::new(rows[0]["directory"].as_str().unwrap());
            let report = wave::load_json(&take.join("session.json"))?;
            assert_eq!(report["first_audio_time_ns"], first);
            assert_eq!(report["statistics"]["input_frames"], 480);
            let actual = report["actual_preroll_seconds"].as_f64().unwrap();
            let expected = if flags & 4 == 0 {
                (1_000_000_000 - first) as f64 / 1e9
            } else {
                0.
            };
            assert!(
                (actual - expected).abs() < 1e-12,
                "first={first}, flags={flags}, save_raw={save_raw}: {report}"
            );
        }
    }
    Ok(())
}

#[test]
fn empty_take_has_no_preroll() -> Result<()> {
    let root = common::output("empty-preroll");
    let origin = clock::now_ns();
    let mut ring = Ring::new(
        json!({"output_root":root,"save_raw":false,"preroll_seconds":1.5}),
        origin,
        Arc::new(|_| {}),
    )?;
    ring.command(
        json!({"event":"recording_started","source":"studio","qpc_ns":origin + 1_000_000_000}),
    )?;
    ring.finish("test_finished");
    let rows = session::list(&root)?;
    let take = Path::new(rows[0]["directory"].as_str().unwrap());
    let report = wave::load_json(&take.join("session.json"))?;
    assert_eq!(report["first_audio_time_ns"], -1);
    assert_eq!(report["actual_preroll_seconds"], 0.0);
    assert_eq!(report["statistics"]["input_frames"], 0);
    Ok(())
}
