//! Windows Media Foundation integration without a microphone, OSC peer or Spout sender.
#![cfg(windows)]

#[path = "../../../../crates/vsm-core/tests/common/mod.rs"]
mod common;

use super::Studio;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vsm_core::{
    session,
    wave::{self, WaveReader},
};
use vsm_live::{clock, engine::Engine, obs_link::ObsRecording};

struct TestRoot(PathBuf);
impl TestRoot {
    fn new() -> Result<Self> {
        let name = format!(
            "vsm-spout-integration-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        // This exact unique directory was created by this test; no user take is reused.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn studio(root: &Path) -> Result<Studio> {
    vsm_core::dsp::preload()?;
    let output_root = root.join("takes");
    fs::create_dir(&output_root)?;
    let events = root.join("fixture.events.jsonl");
    common::events(&events, 20)?;
    let video_path = root.join("video.json");
    wave::save_json(
        &video_path,
        &json!({
            "enabled":true, "follow_spout_recording":true,
            "sender_name":super::video_connection::SYNTHETIC_SOURCE,
            "fps":30, "audio_offset_ms":0,
        }),
    )?;
    let video = super::video::VideoRecording::load(video_path)?;
    let mut config = session::defaults();
    config["output_root"] = json!(output_root);
    config["follow_vrchat_mute"] = json!(false);
    config["preroll_seconds"] = json!(0.25);
    config["fixture"] = json!(true);
    config["fixture_events_path"] = json!(events);
    config["seconds"] = json!(20.);
    let engine = start_engine(&config, &video)?;
    Ok(Studio {
        config,
        settings_path: root.join("settings.json"),
        fixture: json!({"fixture":true}),
        engine: Some(engine),
        input_device: Value::Null,
        input_stopping: false,
        monitor: Arc::new(Mutex::new(None)),
        render: None,
        sessions: HashSet::new(),
        output_roots: HashSet::from([output_root]),
        obs_settings: json!({"enabled":false}),
        obs_settings_path: root.join("obs-link.json"),
        obs_link: None,
        obs: ObsRecording::default(),
        video,
        spout: super::spout_recording::SpoutRecording::default(),
        closing: Arc::new(AtomicBool::new(false)),
    })
}

fn start_engine(config: &Value, video: &super::video::VideoRecording) -> Result<Engine> {
    let output = video.audio_output();
    Engine::start(
        config.clone(),
        Arc::new(move |samples, at| {
            output(samples, at);
            Ok(())
        }),
    )
}

fn wait_for(label: &str, mut ready: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !ready() {
        ensure!(Instant::now() < deadline, "Timed out waiting for {label}");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn sample(studio: &mut Studio, present: Option<bool>, ready: bool) -> Result<()> {
    studio.reconcile_spout(clock::now_ns(), present, ready);
    ensure!(
        studio.spout.error().is_none(),
        "Spout reconciliation: {:?}",
        studio.spout.error()
    );
    Ok(())
}

fn wait_archive(studio: &Studio, completed: u64) -> Result<()> {
    wait_for("WAV finalization", || {
        let status = studio.engine.as_ref().unwrap().status();
        !studio.video.finalizing()
            && studio.video.status()["status"]["state"] == "saved"
            && status["recording"] == false
            && status["gain_locked"] == false
            && status["archive_state"] == "saved"
            && status["takes_completed"].as_u64().unwrap_or(0) >= completed
    })
    .with_context(|| {
        format!(
            "engine status: {}",
            studio.engine.as_ref().unwrap().status()
        )
    })
}

fn verify_take(directory: &Path, source: &str, stop_reason: &str) -> Result<()> {
    let manifest = wave::load_json(&directory.join("session.json"))?;
    let video = wave::load_json(&directory.join("video.json"))?;
    ensure!(manifest["status"] == "stopped", "{manifest}");
    ensure!(manifest["start_event"]["source"] == source, "{manifest}");
    ensure!(manifest["stop_reason"] == stop_reason, "{manifest}");
    ensure!(
        video["status"] == "saved" && video["stop_reason"] == stop_reason,
        "{video}"
    );
    ensure!(
        video["origin_qpc_ns"] == manifest["recording_start_qpc_ns"],
        "start timestamps differ"
    );
    ensure!(
        video["end_qpc_ns"] == manifest["recording_stop_qpc_ns"],
        "stop timestamps differ"
    );
    ensure!(
        video["audio_frames"].as_u64().unwrap_or(0) >= 48_000,
        "missing MP4 audio"
    );
    ensure!(
        video["video_frames"].as_u64().unwrap_or(0) > 0,
        "missing MP4 video"
    );
    let mp4 = fs::read(directory.join("video.mp4"))?;
    ensure!(
        mp4.len() > 1024
            && mp4.windows(4).any(|bytes| bytes == b"ftyp")
            && mp4.windows(4).any(|bytes| bytes == b"moov")
            && mp4.windows(4).any(|bytes| bytes == b"mdat"),
        "MP4 container is incomplete"
    );
    for file in ["live-output.wav", "raw/microphone.wav"] {
        let mut audio = WaveReader::open(&directory.join(file))?;
        ensure!(
            audio.channels == 2 && audio.sample_rate == 48_000 && audio.frames >= 48_000,
            "missing stereo WAV: {file}"
        );
        let frames = audio.frames.min(96_000) as u32;
        let pcm = audio.read(0, frames)?;
        ensure!(
            pcm.iter().any(|sample| sample.abs() > 0.0001),
            "silent fixture: {file}"
        );
    }
    let events: Vec<Value> = fs::read_to_string(directory.join("obs.events.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let starts: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "recording_started")
        .collect();
    let stops: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "recording_stopped")
        .collect();
    ensure!(
        starts.len() == 1 && stops.len() == 1,
        "duplicated or missing recording commands"
    );
    ensure!(
        starts[0]["qpc_ns"] == manifest["recording_start_qpc_ns"]
            && stops[0]["qpc_ns"] == manifest["recording_stop_qpc_ns"]
            && stops[0]["stop_reason"] == stop_reason,
        "recording events differ from manifest"
    );
    Ok(())
}

fn directories(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn stored_bytes(root: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            bytes += stored_bytes(&entry.path())?;
        } else {
            bytes += entry.metadata()?.len();
        }
    }
    Ok(bytes)
}

#[test]
fn spout_on_off_saves_av_and_manual_stop_requires_rearming() -> Result<()> {
    let root = TestRoot::new()?;
    let mut studio = studio(&root.0)?;
    wait_for("fixture input and preview", || {
        studio.video.ready() && studio.engine.as_ref().unwrap().audio_levels()[1] > 0.
    })?;

    // Neither a not-ready receiver nor an OBS-linked setup may start a take.
    sample(&mut studio, Some(true), false)?;
    ensure!(
        !studio.video.recording(),
        "started before the receiver was ready"
    );
    studio.obs_settings["enabled"] = json!(true);
    sample(&mut studio, Some(true), true)?;
    ensure!(!studio.video.recording(), "started while OBS was enabled");
    studio.obs_settings["enabled"] = json!(false);

    sample(&mut studio, Some(true), true)?;
    ensure!(studio.video.recording(), "ON did not start video");
    wait_for("first recording command", || {
        studio.engine.as_ref().unwrap().status()["recording"] == true
    })?;
    thread::sleep(Duration::from_millis(1100));
    sample(&mut studio, None, false)?;
    sample(&mut studio, Some(true), false)?;
    ensure!(
        studio.video.recording(),
        "temporary unknown/not-ready state stopped the take"
    );
    sample(&mut studio, Some(false), false)?;
    ensure!(studio.video.recording(), "one OFF sample stopped the take");
    thread::sleep(Duration::from_millis(550));
    sample(&mut studio, Some(false), false)?;
    ensure!(
        !studio.video.recording(),
        "confirmed OFF did not stop video"
    );
    wait_archive(&studio, 1)?;
    let takes = directories(&root.0.join("takes"))?;
    ensure!(takes.len() == 1, "first ON created multiple takes");
    verify_take(&takes[0], "spout", "spout_output_off")?;

    sample(&mut studio, Some(true), true)?;
    ensure!(
        studio.video.recording(),
        "new ON did not start the second take"
    );
    wait_for("second recording command", || {
        studio.engine.as_ref().unwrap().status()["recording"] == true
    })?;
    thread::sleep(Duration::from_millis(1100));
    studio.spout.manual_stop();
    studio.stop_video(clock::now_ns())?;
    wait_archive(&studio, 2)?;
    for _ in 0..3 {
        sample(&mut studio, Some(true), true)?;
        thread::sleep(Duration::from_millis(200));
    }
    ensure!(
        !studio.video.recording() && studio.spout.waiting_for_off(),
        "manual Stop immediately restarted while Spout remained ON"
    );
    let takes = directories(&root.0.join("takes"))?;
    ensure!(takes.len() == 2, "manual Stop produced additional takes");
    verify_take(&takes[1], "spout", "standalone_video_stopped")?;

    sample(&mut studio, Some(false), false)?;
    thread::sleep(Duration::from_millis(550));
    sample(&mut studio, Some(false), false)?;
    ensure!(
        !studio.spout.waiting_for_off(),
        "confirmed OFF did not rearm"
    );
    sample(&mut studio, Some(true), true)?;
    ensure!(
        studio.video.recording(),
        "rearmed ON did not start the third take"
    );
    wait_for("third recording command", || {
        studio.engine.as_ref().unwrap().status()["recording"] == true
    })?;
    thread::sleep(Duration::from_millis(1100));
    studio.spout.manual_stop();
    studio.stop_video(clock::now_ns())?;
    wait_archive(&studio, 3)?;
    studio.engine.take();
    sample(&mut studio, Some(false), false)?;
    thread::sleep(Duration::from_millis(550));
    sample(&mut studio, Some(false), false)?;
    sample(&mut studio, Some(true), true)?;
    ensure!(
        !studio.video.recording(),
        "Spout ON restarted after input was disabled"
    );
    studio.closing.store(true, Ordering::Relaxed);
    sample(&mut studio, Some(true), true)?;
    ensure!(
        !studio.video.recording(),
        "Spout ON restarted during application exit"
    );
    let takes = directories(&root.0.join("takes"))?;
    ensure!(
        takes.len() == 3,
        "unexpected take count after input/exit gates"
    );
    verify_take(&takes[2], "spout", "standalone_video_stopped")?;
    ensure!(
        stored_bytes(&root.0)? < 40 * 1024 * 1024,
        "fixture exceeded 40 MiB"
    );
    Ok(())
}

fn reconcile(studio: &mut Studio, present: Option<bool>, ready: bool) -> Value {
    studio.reconcile_spout(clock::now_ns(), present, ready);
    studio.spout_status()
}

#[test]
fn spout_start_error_belongs_to_its_attempt_not_later_manual_takes() -> Result<()> {
    let root = TestRoot::new()?;
    let mut studio = studio(&root.0)?;
    wait_for("fixture input and preview", || {
        studio.video.ready() && studio.engine.as_ref().unwrap().audio_levels()[1] > 0.
    })?;
    let takes = root.0.join("takes");
    let blocked = root.0.join("blocked-output");
    fs::write(&blocked, b"not a directory")?;

    // A failed automatic start is reported and is not retried while Spout stays ON.
    studio.config["output_root"] = json!(blocked);
    let failed = reconcile(&mut studio, Some(true), true);
    ensure!(
        !studio.video.recording() && failed["state"] == "failed" && failed["error"] != "",
        "automatic start failure was not reported: {failed}"
    );
    ensure!(
        reconcile(&mut studio, Some(true), true) == failed && !studio.video.recording(),
        "failed automatic start retried or lost its error"
    );
    // A manual start that fails for the same cause leaves that failure current.
    ensure!(
        studio.begin_video("studio").is_err(),
        "blocked manual start succeeded"
    );
    ensure!(
        reconcile(&mut studio, Some(true), true) == failed,
        "failed manual start hid the current Spout error"
    );

    // After fixing the cause, a manual take succeeds while Spout remains ON.
    studio.config["output_root"] = json!(takes);
    studio.begin_video("studio")?;
    wait_for("manual recording command", || {
        studio.engine.as_ref().unwrap().status()["recording"] == true
    })?;
    let recording = reconcile(&mut studio, Some(true), true);
    ensure!(recording["state"] == "recording", "{recording}");
    thread::sleep(Duration::from_millis(1100));
    studio.spout.manual_stop();
    studio.stop_video(clock::now_ns())?;
    wait_archive(&studio, 1)?;
    for _ in 0..3 {
        let paused = reconcile(&mut studio, Some(true), true);
        ensure!(
            !studio.video.recording() && paused["state"] == "paused" && paused["error"] == "",
            "a saved manual take re-displayed the old Spout error: {paused}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    let saved = directories(&takes)?;
    ensure!(saved.len() == 1, "manual take count: {}", saved.len());
    verify_take(&saved[0], "studio", "standalone_video_stopped")?;

    // OFF→ON re-arms automatic recording; a new real failure is reported again.
    reconcile(&mut studio, Some(false), false);
    thread::sleep(Duration::from_millis(550));
    let waiting = reconcile(&mut studio, Some(false), false);
    ensure!(
        waiting["state"] == "waiting" && waiting["error"] == "",
        "{waiting}"
    );
    studio.config["output_root"] = json!(blocked);
    let again = reconcile(&mut studio, Some(true), true);
    ensure!(
        !studio.video.recording() && again["state"] == "failed" && again["error"] != "",
        "new automatic start failure was hidden: {again}"
    );

    // Disabling input forgets the paused attempt, including its error.
    studio.engine.take();
    let disabled = reconcile(&mut studio, Some(true), true);
    ensure!(disabled["state"] == "input_waiting", "{disabled}");
    studio.config["output_root"] = json!(takes);
    studio.engine = Some(start_engine(&studio.config, &studio.video)?);
    let enabled = reconcile(&mut studio, Some(false), false);
    ensure!(
        enabled["state"] == "waiting" && enabled["error"] == "",
        "input OFF/ON kept an error from the previous attempt: {enabled}"
    );
    Ok(())
}
