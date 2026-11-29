#[path = "../../vsm-core/tests/common/mod.rs"]
mod common;
use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use vsm_core::{
    session,
    wave::{self, WaveReader},
};
use vsm_live::engine::Engine;

fn udp(address: &str, tag: &str, time: i64) -> Value {
    let mut bytes = Vec::new();
    for value in [address, tag] {
        bytes.extend(value.as_bytes());
        bytes.push(0);
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }
    if address == "/avatar/change" {
        bytes.extend(b"avtr-test\0");
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }
    json!({"kind":"udp","receive_time_ns":time,"datagram_base64":STANDARD.encode(bytes)})
}
fn snapshot(muted: bool, time: i64, start: i64) -> Value {
    json!({"kind":"snapshot","address":"/avatar/parameters/MuteSelf","receive_time_ns":time,"request_start_ns":start,
        "body":json!({"FULL_PATH":"/avatar/parameters/MuteSelf","TYPE":if muted{"T"}else{"F"},"ACCESS":1,"VALUE":[muted]}).to_string()})
}
fn expected_mute(at: i64) -> bool {
    at < 300_000_000
        || (800_000_000..1_300_000_000).contains(&at)
        || (1_600_000_000..1_900_000_000).contains(&at)
}

#[test]
fn muted_raw_preroll_output_and_reprocessing_keep_the_clock() -> Result<()> {
    vsm_core::dsp::preload()?;
    let base = common::output("mute-ring");
    let path = base.join("events.jsonl");
    common::events(&path, 3)?;
    let mut rows: Vec<Value> = fs::read_to_string(&path)?
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    rows.retain(|r| r["address"] != "/avatar/parameters/MuteSelf");
    rows.extend([
        snapshot(false, 300_000_000, 299_999_999),
        udp("/avatar/parameters/MuteSelf", ",T", 800_000_000),
        // This late HTTP false must not override the newer UDP mute.
        snapshot(false, 950_000_000, 750_000_000),
        udp("/avatar/parameters/MuteSelf", ",F", 1_300_000_000),
        udp("/avatar/change", ",s", 1_600_000_000),
        snapshot(false, 1_750_000_000, 1_500_000_000),
        snapshot(false, 1_900_000_000, 1_899_999_999),
    ]);
    rows.sort_by_key(|r| r["receive_time_ns"].as_i64().unwrap());
    let mut file = fs::File::create(&path)?;
    for row in rows {
        writeln!(file, "{row}")?;
    }
    drop(file);
    let mut config = session::defaults();
    config["follow_vrchat_mute"] = json!(true);
    config["fixture"] = json!(true);
    config["seconds"] = json!(2.7);
    config["fixture_events_path"] = json!(path);
    config["output_root"] = json!(base.join("takes"));
    config["preroll_seconds"] = json!(1.5);
    let delivered = Arc::new(Mutex::new(Vec::<(i64, Vec<f32>)>::new()));
    let collect = delivered.clone();
    let mut engine = Engine::start(
        config,
        Arc::new(move |samples, at| {
            collect.lock().unwrap().push((at, samples.to_vec()));
            Ok(())
        }),
    )?;
    assert!(engine.mute_signal().load(Ordering::Acquire));
    thread::sleep(Duration::from_millis(1100));
    assert!(engine.mute_signal().load(Ordering::Acquire));
    engine.command(json!({"event":"recording_started","source":"studio"}))?;
    thread::sleep(Duration::from_millis(1200));
    engine.command(json!({"event":"recording_stopped"}))?;
    thread::sleep(Duration::from_millis(450));
    engine.join();
    let status = engine.status();
    assert_eq!(status["state"], "stopped", "{status}");
    let rows = session::list(&base.join("takes"))?;
    assert_eq!(rows.as_array().unwrap().len(), 1, "{status}");
    let take = std::path::Path::new(rows[0]["directory"].as_str().unwrap());
    let metadata = wave::load_json(&take.join("session.json"))?;
    assert_eq!(metadata["config"]["follow_vrchat_mute"], true);
    assert!(metadata["actual_preroll_seconds"].as_f64().unwrap() > 0.8);
    let mut raw = WaveReader::open(&take.join("raw/microphone.wav"))?;
    let mut clock = session::Lines::open(&take.join("raw/audio.clock.jsonl"))?;
    let mut checked = 0u64;
    let mut audible = 0;
    while let Some(row) = clock.next.take() {
        let first = row["file_frame_start"].as_u64().unwrap();
        let count = row["frames"].as_u64().unwrap() as u32;
        let pcm = raw.read(first, count)?;
        for (i, pair) in pcm.chunks_exact(2).enumerate() {
            let at = row["recorded_time_ns"].as_i64().unwrap() + i as i64 * 1_000_000_000 / 48000;
            if expected_mute(at) {
                assert_eq!(pair, &[0., 0.], "raw speech leaked at {at}");
            } else if pair.iter().any(|s| *s != 0.) {
                audible += 1;
            }
        }
        checked += count as u64;
        clock.advance()?;
    }
    assert_eq!(checked, raw.frames);
    assert!(audible > 4800, "unmute did not restore raw voice");
    let origin = status["engine_report"]["session_origin_ns"]
        .as_i64()
        .unwrap();
    let mut output_audible = 0;
    for (at, samples) in delivered.lock().unwrap().iter() {
        for (i, pair) in samples.chunks_exact(2).enumerate() {
            let source = at - origin - 300_000_000 + i as i64 * 1_000_000_000 / 48000;
            if expected_mute(source) {
                assert_eq!(pair, &[0., 0.], "processed speech leaked at {source}");
            } else if pair.iter().any(|s| *s != 0.) {
                output_audible += 1;
            }
        }
    }
    assert!(
        output_audible > 4800,
        "unmute did not restore processed output"
    );
    let report = session::reprocess(take, &json!({}), &AtomicBool::new(false), |_| {}, false)?;
    assert_eq!(report["status"], "complete");
    Ok(())
}

#[test]
fn legacy_take_does_not_inherit_new_mute_default() -> Result<()> {
    let base = common::output("legacy-mute");
    let take = common::fixture(&base)?;
    let file = take.join("session.json");
    let mut metadata = wave::load_json(&file)?;
    metadata["config"]
        .as_object_mut()
        .unwrap()
        .remove("follow_vrchat_mute");
    wave::save_json(&file, &metadata)?;
    let info = session::inspect(&take)?;
    assert_eq!(info["config"]["follow_vrchat_mute"], false);
    assert_eq!(session::defaults()["follow_vrchat_mute"], true);
    assert!(session::settings(&json!({"follow_vrchat_mute":"false"})).is_err());
    Ok(())
}

#[test]
fn monitor_mute_tracks_receipts_without_waiting_for_capture_processing() -> Result<()> {
    vsm_core::dsp::preload()?;
    let base = common::output("mute-receipt");
    let path = base.join("events.jsonl");
    let mut file = fs::File::create(&path)?;
    for row in [
        snapshot(false, 0, 0),
        udp("/avatar/parameters/MuteSelf", ",T", 200_000_000),
        udp("/avatar/parameters/MuteSelf", ",F", 500_000_000),
    ] {
        writeln!(file, "{row}")?;
    }
    drop(file);
    let mut config = session::defaults();
    config["fixture"] = json!(true);
    config["seconds"] = json!(0.8);
    config["fixture_events_path"] = json!(path);
    config["output_root"] = json!(base.join("takes"));
    let mut engine = Engine::start(config, Arc::new(|_, _| Ok(())))?;
    let signal = engine.mute_signal();
    thread::sleep(Duration::from_millis(150));
    assert!(
        !signal.load(Ordering::Acquire),
        "initial unmute was never received"
    );
    thread::sleep(Duration::from_millis(170));
    assert!(
        signal.load(Ordering::Acquire),
        "mute still waited for buffered capture"
    );
    thread::sleep(Duration::from_millis(300));
    assert!(
        !signal.load(Ordering::Acquire),
        "unmute retained the old monitor gate"
    );
    engine.join();
    assert_eq!(engine.status()["state"], "stopped");
    Ok(())
}
