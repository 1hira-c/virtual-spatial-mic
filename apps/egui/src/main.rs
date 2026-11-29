#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};
use vsm_app::{
    AppClient, AppCommand, AppCore, AppOptions,
    playback::{Playback, PlaybackCommand},
};
use vsm_ui::{HostAction, StudioUi, egui};
mod verify;
struct VerificationLogger;
impl log::Log for VerificationLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
            || metadata.target().starts_with("eframe")
            || metadata.target().starts_with("egui")
            || metadata.target().starts_with("wgpu")
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}", record.level(), record.args());
        }
    }
    fn flush(&self) {}
}
static LOGGER: VerificationLogger = VerificationLogger;

struct Desktop {
    client: AppClient,
    ui: StudioUi,
    player: Playback,
    folder_send: mpsc::Sender<(&'static str, Option<PathBuf>)>,
    folders: mpsc::Receiver<(&'static str, Option<PathBuf>)>,
    closing: bool,
    verify: Option<verify::Verify>,
    first_frame: bool,
    _wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    renaming: Vec<(String, String, mpsc::Receiver<()>)>,
    vr: vsm_vr::Overlay,
}
impl Desktop {
    fn new(
        ctx: &eframe::CreationContext<'_>,
        client: AppClient,
        verify: Option<PathBuf>,
        vr_settings: PathBuf,
    ) -> Result<Self> {
        if verify.is_some() {
            eprintln!("Native window and renderer initialized");
        }
        vsm_ui::configure(&ctx.egui_ctx, vsm_ui::JAPANESE_FONT);
        if verify.is_some() {
            eprintln!("Shared GUI configured");
        }
        let (folder_send, folders) = mpsc::channel();
        let wake_context = ctx.egui_ctx.clone();
        let wake = client.watch(move || wake_context.request_repaint());
        let player = Playback::new()?;
        let vr = vsm_vr::Overlay::new(vr_settings, client.clone());
        Ok(Self {
            client,
            ui: StudioUi::default(),
            player,
            vr,
            folder_send,
            folders,
            closing: false,
            verify: verify.map(verify::Verify::new).transpose()?,
            first_frame: true,
            _wake: wake,
            renaming: Vec::new(),
        })
    }
}
impl eframe::App for Desktop {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.client.snapshot().closed {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.closing {
                self.closing = true;
                self.vr.request_stop();
                let _ = self.player.command(PlaybackCommand::Play(false));
                if let Err(error) = self.client.send(AppCommand::Shutdown) {
                    self.ui.message = error;
                    self.closing = false;
                }
            }
        }
    }
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        if let Some(verify) = &mut self.verify {
            verify.input(input);
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let first_frame = self.first_frame;
        if self.first_frame {
            if self.verify.is_some() {
                eprintln!("First native UI frame");
            }
            self.first_frame = false;
        }
        let ctx = ui.ctx().clone();
        while let Ok((purpose, path)) = self.folders.try_recv() {
            if let Some(path) = path {
                self.ui.folder_selected(&self.client, purpose, path);
            }
        }
        let mut completed = Vec::new();
        self.renaming
            .retain(|(path, name, reply)| match reply.try_recv() {
                Ok(()) => {
                    completed.push((path.clone(), name.clone()));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.ui
                        .rename_failed("再生の終了を確認できませんでした".into());
                    false
                }
            });
        for (path, name) in completed {
            self.ui.rename_ready(&self.client, path, name);
        }
        if self.closing {
            ui.heading("収録と保存を終了しています…");
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let player = self.player.snapshot();
        let vr = &mut self.vr;
        let actions =
            self.ui
                .show_with_settings(ui, &self.client, &player, self.player.frame(), |ui| {
                    vr.settings_ui(ui)
                });
        if self.verify.is_some()
            && first_frame
            && let Some(window) = _frame.winit_window()
        {
            eprintln!(
                "First native UI layout complete: visible={:?} minimized={:?}",
                window.is_visible(),
                window.is_minimized()
            );
        }
        for action in actions {
            match action {
                HostAction::ChooseFolder(purpose) => {
                    let send = self.folder_send.clone();
                    let wake = ctx.clone();
                    std::thread::spawn(move || {
                        let result = rfd::FileDialog::new()
                            .set_title(if purpose == "session" {
                                "録音フォルダーを開く"
                            } else {
                                "録音の保存先"
                            })
                            .pick_folder();
                        let _ = send.send((purpose, result));
                        wake.request_repaint();
                    });
                }
                HostAction::Reveal(path) => {
                    if let Err(error) = open::that_detached(path) {
                        self.ui.message = error.to_string();
                    }
                }
                HostAction::Playback(command) => {
                    if let Err(error) = self.player.command(command) {
                        self.ui.message = error.to_string();
                    }
                }
                HostAction::Rename { path, name } => match self.player.release_media() {
                    Ok(done) => self.renaming.push((path, name, done)),
                    Err(error) => self.ui.rename_failed(error.to_string()),
                },
            }
        }
        if let Some(verify) = &mut self.verify {
            verify.tick(&ctx, &self.ui, &self.client, &self.player);
        }
    }
}
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut settings, mut fixture, mut verify) = (None, Value::Null, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("Virtual Spatial Mic {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--settings" => {
                settings = Some(PathBuf::from(args.next().context("Missing settings path")?))
            }
            "--fixture-config" => {
                fixture =
                    vsm_app::load_fixture(Path::new(&args.next().context("Missing fixture path")?))?
            }
            "--verify-output" => {
                verify = Some(PathBuf::from(
                    args.next().context("Missing verification output")?,
                ))
            }
            _ => anyhow::bail!("Unknown option: {arg}"),
        }
    }
    if verify.is_some() {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(if std::env::var_os("VSM_EGUI_TRACE").is_some() {
            log::LevelFilter::Trace
        } else {
            log::LevelFilter::Warn
        });
        anyhow::ensure!(
            settings.is_some()
                && fixture["fixture"] == true
                && fixture["fixture_events_path"].is_string(),
            "Verification requires --settings and a synthetic --fixture-config with fixture_events_path"
        );
    }
    let verification_report = verify.as_ref().map(|path| path.join("report.json"));
    let dirs = directories::BaseDirs::new().context("Cannot find application data directory")?;
    // Match Tauri app_local_data_dir exactly; ProjectDirs uses a different layout.
    let data = dirs.data_local_dir().join("net.1hira.virtual-spatial-mic");
    let recordings = directories::UserDirs::new()
        .and_then(|d| {
            d.document_dir()
                .map(|p| p.join("Virtual Spatial Mic/Recordings"))
        })
        .unwrap_or_else(|| data.join("Recordings"));
    let settings = settings.unwrap_or_else(|| data.join("settings.json"));
    let vr_settings = settings.with_file_name("vr.json");
    let core = AppCore::open(AppOptions {
        settings_path: settings,
        recordings_root: recordings,
        fixture,
    })?;
    let client = AppClient::start(core)?;
    if verify.is_some() {
        eprintln!("Application control initialized; starting native window");
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Virtual Spatial Mic")
        .with_inner_size([1120., 800.])
        .with_min_inner_size([820., 640.])
        .with_app_id("net.1hira.virtual-spatial-mic")
        .with_visible(true);
    if verify.is_some() {
        if let Ok(size) = std::env::var("VSM_EGUI_VERIFY_SIZE") {
            let (width, height) = size
                .split_once('x')
                .context("Verification size must be WIDTHxHEIGHT")?;
            let (width, height) = (width.parse::<f32>()?, height.parse::<f32>()?);
            anyhow::ensure!(
                (820.0..=2560.0).contains(&width) && (640.0..=1440.0).contains(&height),
                "Verification size is out of bounds"
            );
            viewport = viewport.with_inner_size([width, height]);
        }
        viewport = viewport
            .with_always_on_top()
            .with_title("VSM egui verification")
            .with_app_id("net.1hira.vsm-egui-verification");
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "Virtual Spatial Mic",
        options,
        Box::new(move |ctx| Ok(Box::new(Desktop::new(ctx, client, verify, vr_settings)?))),
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    if let Some(report) = verification_report {
        anyhow::ensure!(
            vsm_app::load_fixture(&report)?["success"] == true,
            "Native UI verification failed; see {}",
            report.display()
        );
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("Virtual Spatial Mic: {error:#}");
        std::process::exit(1);
    }
}
