use anyhow::Result;
use serde_json::json;
use std::{fs, path::Path};
use vsm_core::{session, wave};
mod common;

#[test]
fn automatic_input_is_default_without_overwriting_legacy_manual_choice() -> Result<()> {
    assert_eq!(session::defaults()["input_mode"], "vrchat");
    assert_eq!(session::settings(&json!({}))?["input_mode"], "vrchat");
    assert_eq!(
        session::settings(&json!({"endpoint_id":"old mic"}))?["input_mode"],
        "manual"
    );
    let value = session::settings(&json!({"input_mode":"vrchat","endpoint_id":"last manual mic"}))?;
    assert_eq!(value["endpoint_id"], "last manual mic");
    assert_eq!(session::settings(&value)?, value);
    for invalid in [json!(null), json!(false), json!("auto"), json!(1)] {
        assert!(session::settings(&json!({"input_mode":invalid})).is_err());
    }
    Ok(())
}

#[test]
fn game_audio_authorizes_only_a_saved_track_inside_the_take() -> Result<()> {
    let root = common::output("game-audio-scope");
    let take = root.join("take");
    fs::create_dir(&take)?;
    wave::save_json(
        &take.join("session.json"),
        &json!({"kind":"native_obs_ring_take","status":"stopped","config":{}}),
    )?;
    let audio = take.join("vrchat-audio.m4a");
    fs::write(&audio, b"test fixture")?;
    assert!(session::game_audio_path(&take).is_err());
    for status in ["finalizing", "failed"] {
        wave::save_json(
            &take.join("video.json"),
            &json!({"status":status,"audio_tracks":2}),
        )?;
        assert!(session::game_audio_path(&take).is_err());
    }
    wave::save_json(
        &take.join("video.json"),
        &json!({"status":"saved","audio_tracks":1}),
    )?;
    assert!(session::game_audio_path(&take).is_err());
    for tracks in [2, 3] {
        wave::save_json(
            &take.join("video.json"),
            &json!({"status":"saved","audio_tracks":tracks,"game_audio":{"path":"../outside.m4a"}}),
        )?;
        assert_eq!(session::game_audio_path(&take)?, audio.canonicalize()?);
        assert_eq!(session::inspect(&take)?["has_game_audio"], true);
    }
    let moved = session::rename(&take, "renamed")?;
    assert_eq!(
        session::game_audio_path(&moved)?,
        moved.join("vrchat-audio.m4a")
    );
    fs::remove_file(moved.join("vrchat-audio.m4a"))?;
    assert!(session::game_audio_path(&moved).is_err());
    assert_eq!(
        session::inspect(Path::new(&moved))?["has_game_audio"],
        false
    );
    Ok(())
}
