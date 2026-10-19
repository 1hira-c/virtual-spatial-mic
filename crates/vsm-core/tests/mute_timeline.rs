mod common;
use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use vsm_core::{
    processor::{AudioPacket, Processor},
    session,
};

fn mute_event(muted: bool, at: i64) -> Value {
    let mut bytes = Vec::new();
    for part in [
        "/avatar/parameters/MuteSelf",
        if muted { ",T" } else { ",F" },
    ] {
        bytes.extend_from_slice(part.as_bytes());
        bytes.push(0);
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }
    json!({"kind":"udp","receive_time_ns":at,"datagram_base64":STANDARD.encode(bytes)})
}

fn processor(follow: bool) -> Result<Processor> {
    let base = common::output("mute-timeline");
    let path = base.join("events.jsonl");
    common::events(&path, 3)?;
    let mut config = session::defaults();
    config["follow_vrchat_mute"] = json!(follow);
    let mut processor = Processor::new(&config, 0, None)?;
    for line in std::fs::read_to_string(path)?.lines() {
        processor.event(serde_json::from_str(line)?)?;
    }
    Ok(processor)
}

fn packet(frame: u64, mono: &[f32]) -> AudioPacket {
    AudioPacket {
        samples: mono.iter().flat_map(|&v| [v, 0.]).collect(),
        frames: mono.len() as u32,
        channels: 2,
        flags: 0,
        device: frame,
        file: frame,
        time: 1_000_000_000 + (frame * 1_000_000_000 / 48_000) as i64,
    }
}

#[test]
fn sub_block_mute_silences_processed_samples_and_discards_dsp_history() -> Result<()> {
    let mut p = processor(true)?;
    p.event(mute_event(
        true,
        1_000_000_000 + 128 * 1_000_000_000 / 48_000,
    ))?;
    p.event(mute_event(
        false,
        1_000_000_000 + 144 * 1_000_000_000 / 48_000,
    ))?;
    let mut input = vec![0.; 512];
    input[..128].fill(0.1);
    let blocks = p.push(&packet(0, &input), 0)?;
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].pose["vrchat_muted_frames"], 16);
    assert_eq!(blocks[1].pose["vrchat_muted_frames"], 0);
    assert_eq!(
        blocks[0].pose["valid"], true,
        "mute must not invalidate position"
    );
    assert!(blocks[0].samples[..128 * 2].iter().any(|v| v.abs() > 1e-6));
    assert!(
        blocks[0].samples[128 * 2..].iter().all(|v| *v == 0.),
        "pre-mute FIR tail leaked after unmute"
    );
    assert!(blocks[1].samples.iter().all(|v| *v == 0.));
    assert_eq!(p.statistics()["vrchat_muted_frames"], 16);
    Ok(())
}

#[test]
fn full_mute_preserves_valid_pose_and_configuration_can_disable_it() -> Result<()> {
    for follow in [true, false] {
        let mut p = processor(follow)?;
        p.event(mute_event(true, 1_000_000_000))?;
        let block = p.push(&packet(0, &[0.1; 256]), 0)?.remove(0);
        assert_eq!(block.pose["valid"], true);
        assert_eq!(
            block.pose["vrchat_muted_frames"],
            if follow { 256 } else { 0 }
        );
        assert_eq!(block.samples.iter().any(|v| *v != 0.), !follow);
    }
    Ok(())
}

#[test]
fn processor_checkpoint_restores_pending_mute_and_old_checkpoints_remain_usable() -> Result<()> {
    let mut p = processor(true)?;
    p.event(mute_event(true, 1_010_000_000))?;
    p.push(&packet(0, &[0.; 256]), 0)?;
    let state = p.checkpoint();
    let mut q = Processor::new(&session::defaults(), 0, None)?;
    q.restore(&state)?;
    let a = p.push(&packet(256, &[0.1; 512]), 0)?;
    let b = q.push(&packet(256, &[0.1; 512]), 0)?;
    for (a, b) in a.iter().zip(&b) {
        assert_eq!(a.pose["vrchat_muted_frames"], b.pose["vrchat_muted_frames"]);
        assert_eq!(a.pose["vrchat_mute"], b.pose["vrchat_mute"]);
    }
    let mut old = state;
    old.as_object_mut().unwrap().remove("voice_mute");
    let mut config = session::defaults();
    config.as_object_mut().unwrap().remove("follow_vrchat_mute");
    let mut legacy = Processor::new(&config, 0, None)?;
    legacy.restore(&old)?;
    assert_eq!(
        legacy.push(&packet(256, &[0.1; 256]), 0)?[0].pose["vrchat_muted_frames"],
        0
    );
    Ok(())
}

#[test]
fn processor_applies_fresh_http_failures_at_sample_boundaries() -> Result<()> {
    let receipt: i64 = 1_000_000_000 + 128 * 1_000_000_000 / 48_000;
    let request: i64 = 1_000_000_000 + 100 * 1_000_000_000 / 48_000;
    let error = json!({"kind":"snapshot_error","address":"/avatar/parameters/MuteSelf",
        "receive_time_ns":receipt,"request_start_ns":request,"error":"timeout"});
    let invalid = json!({"kind":"snapshot","address":"/avatar/parameters/MuteSelf",
        "receive_time_ns":receipt,"request_start_ns":request,
        "body":json!({"FULL_PATH":"/avatar/parameters/MuteSelf","TYPE":"T","ACCESS":1,"VALUE":["false"]}).to_string()});
    for unavailable in [error, invalid] {
        let mut p = processor(true)?;
        p.event(unavailable)?;
        p.event(mute_event(
            false,
            1_000_000_000 + 144 * 1_000_000_000 / 48_000,
        ))?;
        let mut input = vec![0.; 512];
        input[..128].fill(0.1);
        let blocks = p.push(&packet(0, &input), 0)?;
        assert_eq!(blocks[0].pose["vrchat_muted_frames"], 16);
        assert_eq!(blocks[0].pose["valid"], true);
        assert!(blocks[0].samples[..128 * 2].iter().any(|v| v.abs() > 1e-6));
        assert!(blocks[0].samples[128 * 2..].iter().all(|v| *v == 0.));
        assert!(blocks[1].samples.iter().all(|v| *v == 0.));
    }
    Ok(())
}
