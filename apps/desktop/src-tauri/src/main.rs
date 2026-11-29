#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[cfg(any(windows, target_os = "linux"))]
mod media;
mod preview;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use vsm_app::{AppCore, AppOptions};
use vsm_core::wave;
type CommandResult<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn playback_source(app: &tauri::AppHandle, path: &Path) -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        app.state::<media::Media>().source(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        app.asset_protocol_scope().allow_file(path)?;
        Ok(vsm_app::plain(path))
    }
}
#[tauri::command]
async fn studio_status(app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    let metrics = app.state::<preview::Cache>().metrics();
    let mut status = tauri::async_runtime::spawn_blocking(move || vsm_app::studio_status(&core))
        .await
        .map_err(err)??;
    status["video"]["preview_transport"] = metrics;
    status["runtime"] = serde_json::json!("Rust / Tauri");
    Ok(status)
}
#[tauri::command]
async fn audio_levels(app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::audio_levels(&core))
        .await
        .map_err(err)?
}
#[tauri::command]
async fn audio_devices(app: tauri::AppHandle) -> CommandResult<Value> {
    let _ = app;
    tauri::async_runtime::spawn_blocking(move || vsm_app::audio_devices())
        .await
        .map_err(err)?
}
#[tauri::command]
async fn input_enable(enabled: bool, app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::input_enable(enabled, &core))
        .await
        .map_err(err)?
}
#[tauri::command]
async fn record_control(recording: bool, app: tauri::AppHandle) -> CommandResult<()> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::record_control(recording, &core))
        .await
        .map_err(err)?
}
#[tauri::command]
async fn video_sources(app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::video_sources(&core))
        .await
        .map_err(err)?
}
#[tauri::command]
async fn video_configure(value: Value, app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::video_configure(value, &core))
        .await
        .map_err(err)?
}
#[tauri::command]
async fn video_preview(app: tauri::AppHandle) -> CommandResult<Value> {
    let core = app.state::<AppCore>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || vsm_app::video_preview(&core))
        .await
        .map_err(err)?
}
#[tauri::command]
fn configure_gain(gain_db: f64, state: State<AppCore>) -> CommandResult<f64> {
    vsm_app::configure_gain(gain_db, state.state())
}
#[tauri::command]
fn configure(value: Value, state: State<AppCore>) -> CommandResult<Value> {
    vsm_app::configure(value, state.state())
}
#[tauri::command]
fn recordings(state: State<AppCore>) -> CommandResult<Value> {
    vsm_app::recordings(state.state())
}
#[tauri::command]
fn obs_link_configure(value: Value, state: State<AppCore>) -> CommandResult<()> {
    vsm_app::obs_link_configure(value, &state, state.state())
}
#[tauri::command]
fn monitor_enable(enabled: bool, endpoint: String, state: State<AppCore>) -> CommandResult<()> {
    vsm_app::monitor_enable(enabled, endpoint, state.state())
}
#[tauri::command]
fn reprocess_recording(path: String, options: Value, state: State<AppCore>) -> CommandResult<()> {
    vsm_app::reprocess_recording(path, options, state.state())
}
#[tauri::command]
fn cancel_reprocess(state: State<AppCore>) -> CommandResult<()> {
    vsm_app::cancel_reprocess(state.state())
}
#[tauri::command]
fn rename_recording(path: String, name: String, state: State<AppCore>) -> CommandResult<Value> {
    vsm_app::rename_recording(path, name, state.state())
}
#[tauri::command]
async fn choose_folder(purpose: String, app: tauri::AppHandle) -> CommandResult<Option<Value>> {
    if purpose != "recordings" && purpose != "session" {
        return Err("Invalid folder purpose".into());
    }
    let picker = app.clone();
    let title = if purpose == "session" {
        "録音フォルダーを開く"
    } else {
        "録音の保存先"
    };
    let path = tauri::async_runtime::spawn_blocking(move || {
        picker
            .dialog()
            .file()
            .set_title(title)
            .blocking_pick_folder()
            .map(|p| p.into_path())
    })
    .await
    .map_err(err)?;
    let Some(path) = path else { return Ok(None) };
    vsm_app::choose_folder(purpose, path.map_err(err)?, app.state::<AppCore>().state())
}
#[tauri::command]
fn recording_audio(path: String, original: bool, app: tauri::AppHandle) -> CommandResult<String> {
    let core = app.state::<AppCore>();
    let path = vsm_app::recording_audio(path, original, core.state())?;
    playback_source(&app, &path).map_err(err)
}
#[tauri::command]
fn recording_video(path: String, app: tauri::AppHandle) -> CommandResult<String> {
    let core = app.state::<AppCore>();
    let path = vsm_app::recording_video(path, core.state())?;
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(source) = app
        .state::<media::Media>()
        .video_source(&path)
        .map_err(err)?
    {
        return Ok(source);
    }
    playback_source(&app, &path).map_err(err)
}
#[tauri::command]
fn recording_game_audio(path: String, app: tauri::AppHandle) -> CommandResult<String> {
    let core = app.state::<AppCore>();
    let path = vsm_app::recording_game_audio(path, core.state())?;
    playback_source(&app, &path).map_err(err)
}
#[tauri::command]
fn reveal_recordings_root(app: tauri::AppHandle) -> CommandResult<()> {
    let core = app.state::<AppCore>();
    let path = vsm_app::reveal_recordings_root(&core, core.state())?;
    app.opener()
        .open_path(vsm_app::plain(&path), None::<&str>)
        .map_err(err)
}
#[tauri::command]
fn reveal_recording(path: String, app: tauri::AppHandle) -> CommandResult<()> {
    let core = app.state::<AppCore>();
    let path = vsm_app::reveal_recording(path, core.state())?;
    app.opener()
        .open_path(vsm_app::plain(&path), None::<&str>)
        .map_err(err)
}
fn run() -> Result<()> {
    let mut fixture = Value::Null;
    let mut settings_override = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fixture-config" => {
                fixture = wave::load_json(Path::new(&args.next().context("Missing fixture path")?))?
            }
            "--settings" => {
                settings_override =
                    Some(PathBuf::from(args.next().context("Missing settings path")?))
            }
            _ => anyhow::bail!("Unknown option: {arg}"),
        }
    }
    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("vsm-preview", |context, request, responder| {
            let app = context.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(preview::serve(&app, request))
            });
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            #[cfg(any(windows, target_os = "linux"))]
            app.manage(media::Media::default());
            let data = app.path().app_local_data_dir()?;
            let root = app
                .path()
                .document_dir()
                .map(|p| p.join("Virtual Spatial Mic/Recordings"))
                .unwrap_or_else(|_| data.join("Recordings"));
            app.manage(preview::Cache::default());
            app.manage(AppCore::open(AppOptions {
                settings_path: settings_override
                    .clone()
                    .unwrap_or_else(|| data.join("settings.json")),
                recordings_root: root,
                fixture: fixture.clone(),
            })?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            studio_status,
            audio_levels,
            audio_devices,
            configure,
            configure_gain,
            choose_folder,
            recordings,
            input_enable,
            record_control,
            video_sources,
            video_configure,
            video_preview,
            recording_video,
            recording_game_audio,
            monitor_enable,
            obs_link_configure,
            reprocess_recording,
            cancel_reprocess,
            recording_audio,
            rename_recording,
            reveal_recordings_root,
            reveal_recording
        ])
        .build(tauri::generate_context!())?
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(core) = app.try_state::<AppCore>() {
                    core.close();
                }
            }
        });
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("Virtual Spatial Mic: {e:#}");
    }
}
