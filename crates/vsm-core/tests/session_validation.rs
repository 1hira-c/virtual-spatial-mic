use anyhow::Result;
use serde_json::{Value, json};
use std::{
    fs,
    panic::catch_unwind,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use vsm_core::{session, wave};

fn output(label: &str) -> Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?
        .join("out/rust-tests")
        .join(format!(
            "session-validation-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
    fs::create_dir_all(&root)?;
    Ok(root)
}

fn take(root: &Path, name: &str, config: Option<Value>) -> Result<PathBuf> {
    let directory = root.join(name);
    fs::create_dir(&directory)?;
    let mut manifest = json!({"kind":"native_obs_ring_take","status":"stopped"});
    if let Some(config) = config {
        manifest["config"] = config;
    }
    wave::save_json(&directory.join("session.json"), &manifest)?;
    Ok(directory)
}

fn malformed_configs() -> Vec<Value> {
    vec![
        json!(false),
        json!(true),
        json!(0),
        json!(-1),
        json!(1.5),
        json!(""),
        json!("legacy"),
        json!([]),
        json!([{"follow_vrchat_mute": true}]),
    ]
}

#[test]
fn malformed_configs_return_errors_without_poisoning_shared_state() -> Result<()> {
    let root = output("inspect")?;
    let healthy = take(&root, "healthy", Some(json!({"follow_vrchat_mute":true})))?;
    // Desktop commands hold their shared state lock while inspecting a take.
    let completed_calls = Mutex::new(0);
    for (index, config) in malformed_configs().into_iter().enumerate() {
        let bad = take(&root, &format!("bad-{index}"), Some(config.clone()))?;
        let outcome = catch_unwind(|| {
            let mut completed = completed_calls.lock().unwrap();
            let result = session::inspect(&bad);
            *completed += 1;
            result
        });
        assert!(outcome.is_ok(), "inspect panicked for config={config}");
        assert_eq!(
            outcome.unwrap().unwrap_err().to_string(),
            "Invalid settings object",
            "config={config}"
        );
        assert!(!completed_calls.is_poisoned());
        let mut completed = completed_calls.lock().unwrap();
        assert_eq!(
            session::inspect(&healthy)?["config"]["follow_vrchat_mute"],
            true
        );
        *completed += 1;
        assert_eq!(*completed, (index + 1) * 2);
    }
    Ok(())
}

#[test]
fn list_keeps_healthy_takes_and_error_rows_under_the_shared_lock() -> Result<()> {
    let root = output("list")?;
    let bad_configs = malformed_configs();
    for (index, config) in bad_configs.iter().enumerate() {
        take(&root, &format!("bad-{index}"), Some(config.clone()))?;
    }
    let healthy = take(
        &root,
        "healthy",
        Some(json!({"follow_vrchat_mute":true,"gain_db":-12.0})),
    )?;
    take(&root, "legacy", Some(json!({})))?;
    let completed_calls = Mutex::new(0);
    let outcome = catch_unwind(|| {
        let mut completed = completed_calls.lock().unwrap();
        let result = session::list(&root);
        *completed += 1;
        result
    });
    assert!(outcome.is_ok(), "listing malformed takes must not panic");
    let rows = outcome.unwrap()?;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), bad_configs.len() + 2);
    for index in 0..bad_configs.len() {
        let name = format!("bad-{index}");
        let row = rows.iter().find(|row| row["name"] == name).unwrap();
        assert_eq!(row["can_reprocess"], false);
        assert_eq!(row["audio_path"], "");
        assert_eq!(row["message"], "Invalid settings object");
        assert!(row["directory"].as_str().is_some());
    }
    let row = rows.iter().find(|row| row["name"] == "healthy").unwrap();
    assert_eq!(row["kind"], "native_obs_ring_take");
    assert_eq!(row["status"], "stopped");
    assert_eq!(row["config"]["follow_vrchat_mute"], true);
    assert_eq!(row["config"]["gain_db"], -12.0);
    let legacy = rows.iter().find(|row| row["name"] == "legacy").unwrap();
    assert_eq!(legacy["config"]["follow_vrchat_mute"], false);
    assert!(!completed_calls.is_poisoned());
    let mut completed = completed_calls.lock().unwrap();
    assert_eq!(*completed, 1);
    assert_eq!(session::inspect(&healthy)?["status"], "stopped");
    assert_eq!(session::list(&root)?.as_array().unwrap().len(), rows.len());
    *completed += 1;
    Ok(())
}

#[test]
fn legacy_missing_or_null_configs_and_explicit_mute_settings_remain_compatible() -> Result<()> {
    let root = output("compatibility")?;
    for (name, config, follow_mute) in [
        ("missing", None, false),
        ("null", Some(Value::Null), false),
        ("empty-object", Some(json!({})), false),
        (
            "explicit-true",
            Some(json!({"follow_vrchat_mute":true})),
            true,
        ),
        (
            "explicit-false",
            Some(json!({"follow_vrchat_mute":false})),
            false,
        ),
        (
            "old-manual-mic",
            Some(json!({"endpoint_id":"old mic"})),
            false,
        ),
    ] {
        let directory = take(&root, name, config)?;
        let before = fs::read(directory.join("session.json"))?;
        let info = session::inspect(&directory)?;
        assert_eq!(info["config"]["follow_vrchat_mute"], follow_mute, "{name}");
        assert_eq!(info["config"]["gain_db"], -18.0, "{name}");
        if name == "old-manual-mic" {
            assert_eq!(info["config"]["input_mode"], "manual");
            assert_eq!(info["config"]["endpoint_id"], "old mic");
        }
        assert_eq!(fs::read(directory.join("session.json"))?, before);
    }
    assert_eq!(session::defaults()["follow_vrchat_mute"], true);
    assert_eq!(session::settings(&json!({}))?["follow_vrchat_mute"], true);
    Ok(())
}

#[test]
fn invalid_object_fields_still_use_existing_settings_validation() -> Result<()> {
    let root = output("settings")?;
    for (index, config) in [
        json!({"follow_vrchat_mute":null}),
        json!({"follow_vrchat_mute":"false"}),
        json!({"gain_db":1}),
        json!({"input_mode":"unknown"}),
    ]
    .into_iter()
    .enumerate()
    {
        let expected = session::settings(&config).unwrap_err().to_string();
        let directory = take(&root, &format!("invalid-{index}"), Some(config))?;
        assert_eq!(
            session::inspect(&directory).unwrap_err().to_string(),
            expected
        );
    }
    Ok(())
}
