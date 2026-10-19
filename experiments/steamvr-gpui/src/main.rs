#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "256"]
mod gpu;
mod model;
mod openvr;
mod panel;
mod self_test;
use anyhow::{Context, Result, ensure};
use model::{Pointer, Shared};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tauri::{Manager, State};

#[derive(Clone)]
pub struct Options {
    pub overlay: bool,
    pub soak: bool,
    pub self_test: bool,
    pub show: bool,
    pub gpui_visible: bool,
    pub seconds: f64,
    pub snapshot_after: u64,
    pub report: PathBuf,
    pub snapshot_path: PathBuf,
}
impl Options {
    fn parse() -> Result<Self> {
        let mut args = std::env::args().skip(1);
        let mut o = Self {
            overlay: false,
            soak: false,
            self_test: false,
            show: false,
            gpui_visible: false,
            seconds: 30.,
            snapshot_after: 0,
            report: PathBuf::new(),
            snapshot_path: PathBuf::new(),
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--overlay" => o.overlay = true,
                "--self-test" => {
                    o.self_test = true;
                    o.soak = true;
                }
                "--soak" => o.soak = true,
                "--show" => o.show = true,
                "--gpui-visible" => o.gpui_visible = true,
                "--seconds" => o.seconds = args.next().context("Missing seconds")?.parse()?,
                "--snapshot-after" => {
                    o.snapshot_after = args.next().context("Missing snapshot frame")?.parse()?
                }
                "--report" => o.report = PathBuf::from(args.next().context("Missing report path")?),
                _ => anyhow::bail!("Unknown argument: {arg}"),
            }
        }
        ensure!(
            o.seconds.is_finite() && (0. ..=3600.).contains(&o.seconds),
            "Seconds must be 0..3600"
        );
        if o.report.as_os_str().is_empty() {
            o.report = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../out/steamvr-gpui")
                .join(format!(
                    "probe-{}-{}.json",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis(),
                    std::process::id()
                ));
        }
        ensure!(!o.report.exists(), "Report already exists");
        std::fs::create_dir_all(o.report.parent().context("No report directory")?)?;
        o.snapshot_path = o.report.with_extension("bmp");
        Ok(o)
    }
}
type AppState = Arc<Shared>;
#[tauri::command]
fn status(state: State<'_, AppState>) -> Value {
    let mut m = state.metrics.lock().unwrap();
    m.tauri_polls += 1;
    json!({"pid":m.pid,"gpui_thread":m.gpui_thread,"frames":m.frames,"seconds":m.elapsed_seconds,
        "fps":m.frames as f64/m.elapsed_seconds.max(0.001),"texture_size":m.texture_size,"overlay":m.overlay,
        "recording":m.recording,"input":m.input,"video":m.video,"monitor":m.monitor,"gain_db":m.gain_db,
        "hitboxes":m.hitboxes,"commands":m.commands,"errors":m.errors,"finished":m.finished})
}
#[tauri::command]
fn pointer(event: Pointer, state: State<'_, AppState>) -> std::result::Result<(), String> {
    state.enqueue(event).map_err(|e| e.to_string())
}
#[tauri::command]
fn snapshot(state: State<'_, AppState>) {
    state.snapshot.store(true, Ordering::Relaxed);
}
#[tauri::command]
fn reset_runtime(state: State<'_, AppState>) {
    state.reset_vr.store(true, Ordering::Relaxed);
}
#[tauri::command]
fn minimize(app: tauri::AppHandle) -> std::result::Result<(), String> {
    app.get_webview_window("main")
        .context("Host window missing")
        .map_err(|e| e.to_string())?
        .minimize()
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn stop_probe(state: State<'_, AppState>) {
    state.stop.store(true, Ordering::Relaxed);
}

fn run() -> Result<()> {
    let options = Options::parse()?;
    let shared = Shared::new();
    let worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let worker_slot = worker.clone();
    let setup_shared = shared.clone();
    let setup_options = options.clone();
    let app = tauri::Builder::default()
        .manage(shared.clone())
        .invoke_handler(tauri::generate_handler![
            status,
            pointer,
            snapshot,
            reset_runtime,
            minimize,
            stop_probe
        ])
        .setup(move |app| {
            if setup_options.show {
                app.get_webview_window("main").unwrap().show()?;
            }
            let handle = app.handle().clone();
            let s = setup_shared.clone();
            let o = setup_options.clone();
            *worker_slot.lock().unwrap() = Some(
                std::thread::Builder::new()
                    .name("vsm-gpui-probe".into())
                    .spawn(move || {
                        let exit = handle.clone();
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            panel::run(s.clone(), o, handle)
                        }));
                        match result {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                s.error(format!("{e:#}"));
                                exit.exit(1);
                            }
                            Err(_) => {
                                s.error("GPUI worker panicked");
                                exit.exit(1);
                            }
                        }
                        s.metrics.lock().unwrap().finished = true;
                    })?,
            );
            Ok(())
        })
        .build(tauri::generate_context!())?;
    let end = shared.clone();
    let exit_code = app.run_return(move |_, event| {
        if matches!(
            event,
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
        ) {
            end.stop.store(true, Ordering::Relaxed);
        }
    });
    shared.stop.store(true, Ordering::Relaxed);
    let w = worker.lock().unwrap().take();
    let mut worker_joined = false;
    if let Some(w) = w {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !w.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if w.is_finished() {
            let _ = w.join();
            worker_joined = true;
        }
    }
    let m = shared.metrics.lock().unwrap().clone();
    let mut times = m.frame_time_ms.clone();
    times.sort_by(|a, b| a.total_cmp(b));
    let percentile = |fraction: f64| {
        times
            .get(((times.len().saturating_sub(1)) as f64 * fraction) as usize)
            .copied()
    };
    let result = json!({"schema_version":1,"scope":"isolated GPUI/Tauri/OpenVR compatibility probe; mock recording controls",
        "gpui_revision":"56934ec0560bce8929025497411de7f5322fb6ca","metrics":m,
        "frame_cpu_ms":{"p50":percentile(0.5),"p95":percentile(0.95),"max":times.last()},
        "worker_joined":worker_joined,"snapshot":if options.snapshot_path.exists(){Some(options.snapshot_path.file_name().unwrap().to_string_lossy())}else{None}});
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&options.report)?;
    use std::io::Write;
    f.write_all(serde_json::to_string_pretty(&result)?.as_bytes())?;
    ensure!(exit_code == 0, "Host exit code {exit_code}");
    ensure!(m.errors.is_empty(), "Probe failed: {}", m.errors.join("; "));
    ensure!(worker_joined, "GPUI worker did not stop within two seconds");
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
