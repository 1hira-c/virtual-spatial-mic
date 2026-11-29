//! Optional overlay host. Runtime and Vulkan objects live on their own worker.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use vsm_app::AppClient;
use vsm_ui::egui;
mod gpu;
mod input;
#[cfg(target_os = "linux")]
mod monado;
#[cfg(target_os = "linux")]
mod openxr_runtime;
mod presence;
mod settings_ui;
mod steamvr;

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;
const GRAB_FOOTER: u32 = 80;
const FLOATING_HEIGHT: u32 = HEIGHT + GRAB_FOOTER;
fn move_handle_rect() -> egui::Rect {
    egui::Rect::from_center_size(
        egui::pos2(WIDTH as f32 / 2., HEIGHT as f32 + GRAB_FOOTER as f32 / 2.),
        egui::vec2(240., 44.),
    )
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum Runtime {
    #[cfg_attr(windows, default)]
    SteamVr,
    #[cfg_attr(not(windows), default)]
    Monado,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum Hand {
    #[default]
    Left,
    Right,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum SummonButton {
    #[default]
    SecondaryOrMenu,
    Menu,
    Primary,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub runtime: Runtime,
    pub hand: Hand,
    pub button: SummonButton,
    pub double_tap_ms: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            runtime: Runtime::default(),
            hand: Hand::Left,
            button: SummonButton::SecondaryOrMenu,
            double_tap_ms: 350,
        }
    }
}
impl Settings {
    fn normalize(&mut self) {
        self.double_tap_ms = self.double_tap_ms.clamp(150, 800);
        if self.button == SummonButton::Menu {
            self.hand = Hand::Left;
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub connected: bool,
    pub message: String,
    pub gpu: String,
}
struct Desired {
    settings: Settings,
    generation: u64,
    show: u64,
}
struct Control {
    desired: Mutex<Desired>,
    status: Mutex<Status>,
    stop: AtomicBool,
}
pub struct Overlay {
    path: PathBuf,
    control: Arc<Control>,
    worker: Option<thread::JoinHandle<()>>,
    settings_error: String,
}
impl Overlay {
    pub fn new(path: PathBuf, client: AppClient) -> Self {
        let settings = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|data| Ok(serde_json::from_slice::<Settings>(&data)?));
        let (mut settings, error) = match settings {
            Ok(settings) => (settings, String::new()),
            Err(_) if !path.exists() => (Settings::default(), String::new()),
            Err(error) => (
                Settings::default(),
                format!("VR設定を読み込めません：{error}"),
            ),
        };
        settings.normalize();
        let control = Arc::new(Control {
            desired: Mutex::new(Desired {
                settings,
                generation: 0,
                show: 0,
            }),
            status: Mutex::new(Status::default()),
            stop: AtomicBool::new(false),
        });
        let shared = control.clone();
        let worker = thread::Builder::new()
            .name("vsm-overlay".into())
            .spawn(move || worker(shared, client));
        let (worker, error) = match worker {
            Ok(worker) => (Some(worker), error),
            Err(error) => (None, error.to_string()),
        };
        Self {
            path,
            control,
            worker,
            settings_error: error,
        }
    }
    pub fn settings(&self) -> Settings {
        self.control.desired.lock().unwrap().settings.clone()
    }
    pub fn status(&self) -> Status {
        self.control.status.lock().unwrap().clone()
    }
    pub fn request_stop(&self) {
        self.control.stop.store(true, Ordering::Release);
    }
    pub fn show(&self) {
        self.control.desired.lock().unwrap().show += 1;
    }
    pub fn configure(&mut self, mut settings: Settings) -> Result<()> {
        settings.normalize();
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(&settings)?)?;
        std::fs::rename(temporary, &self.path)?;
        let mut desired = self.control.desired.lock().unwrap();
        desired.settings = settings;
        desired.generation += 1;
        self.settings_error.clear();
        Ok(())
    }
}
impl Drop for Overlay {
    fn drop(&mut self) {
        self.request_stop();
        // Drivers may block in xrWaitFrame. Never block PC shutdown on a driver;
        // the worker owns all runtime/GPU objects until it returns.
        if self
            .worker
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            let _ = self.worker.take().unwrap().join();
        }
    }
}
struct Run {
    control: Arc<Control>,
    client: AppClient,
    generation: u64,
    show: u64,
    settings: Settings,
}
impl Run {
    fn alive(&self) -> bool {
        !self.control.stop.load(Ordering::Acquire)
            && self.control.desired.lock().unwrap().generation == self.generation
            && !self.client.snapshot().closed
    }
    fn show_requested(&mut self) -> bool {
        let show = self.control.desired.lock().unwrap().show;
        let changed = show != self.show;
        self.show = show;
        changed
    }
    fn connected(&self, message: &str, gpu: &gpu::Device) {
        *self.control.status.lock().unwrap() = Status {
            connected: true,
            message: message.into(),
            gpu: gpu.name(),
        };
    }
}
fn worker(control: Arc<Control>, client: AppClient) {
    while !control.stop.load(Ordering::Acquire) && !client.snapshot().closed {
        let (settings, generation, show) = {
            let desired = control.desired.lock().unwrap();
            (desired.settings.clone(), desired.generation, desired.show)
        };
        if !settings.enabled {
            *control.status.lock().unwrap() = Status {
                message: "無効".into(),
                ..Default::default()
            };
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut run = Run {
            control: control.clone(),
            client: client.clone(),
            generation,
            show,
            settings,
        };
        let result = match run.settings.runtime {
            Runtime::SteamVr => steamvr::run(&mut run),
            #[cfg(target_os = "linux")]
            Runtime::Monado => monado::run(&mut run),
            #[cfg(not(target_os = "linux"))]
            Runtime::Monado => Err(anyhow::anyhow!("MonadoはLinuxで利用できます")),
        };
        if let Err(error) = result {
            *control.status.lock().unwrap() = Status {
                message: format!("接続待ち：{error:#}"),
                ..Default::default()
            };
        }
        for _ in 0..30 {
            if !run.alive() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
struct Panel {
    context: egui::Context,
    ui: vsm_ui::StudioUi,
    start: Instant,
    movable: bool,
    moving: bool,
    clicks: input::ClickCapture,
}
impl Panel {
    fn new() -> Self {
        let context = egui::Context::default();
        vsm_ui::configure(&context, vsm_ui::JAPANESE_FONT);
        // A VR trigger is a held button, not a touch-screen long press.
        // ClickCapture bounds its lifetime to the original visible control.
        context.options_mut(|options| options.input_options.max_click_duration = f64::INFINITY);
        context.all_styles_mut(|style| {
            style.spacing.interact_size.y = 48.;
            style.spacing.button_padding = egui::vec2(20., 14.);
            for kind in [egui::TextStyle::Body, egui::TextStyle::Button] {
                style
                    .text_styles
                    .insert(kind, egui::FontId::proportional(22.));
            }
        });
        Self {
            context,
            ui: Default::default(),
            start: Instant::now(),
            movable: false,
            moving: false,
            clicks: Default::default(),
        }
    }
    fn frame(&mut self, client: &AppClient, events: Vec<egui::Event>) -> egui::FullOutput {
        let events = self.clicks.filter(events, self.ui.click_regions());
        let height = if self.movable {
            FLOATING_HEIGHT
        } else {
            HEIGHT
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH as f32, height as f32),
            )),
            time: Some(self.start.elapsed().as_secs_f64()),
            events,
            focused: true,
            ..Default::default()
        };
        self.context.run_ui(input, |ui| {
            // The body keeps its original size; only the footer is transparent.
            let body = egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH as f32, HEIGHT as f32),
            );
            ui.painter().rect_filled(body, 0., ui.visuals().panel_fill);
            ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(body));
                egui::Frame::NONE.inner_margin(24.).show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| self.ui.show_overlay(ui, client));
                });
            });
            if self.movable {
                let rect = move_handle_rect();
                let response = ui
                    .interact(rect, ui.id().with("vr-panel-grab"), egui::Sense::drag())
                    .on_hover_cursor(if self.moving {
                        egui::CursorIcon::Grabbing
                    } else {
                        egui::CursorIcon::Grab
                    })
                    .on_hover_text("つかんで移動");
                let alpha = if self.moving {
                    230
                } else if response.hovered() {
                    180
                } else {
                    100
                };
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(rect.center(), egui::vec2(112., 7.)),
                    3.5,
                    egui::Color32::from_white_alpha(alpha),
                );
                self.ui.controls.insert("move_panel", rect);
            }
            if let Some(position) = self.clicks.position {
                let painter = self.context.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::new("vr-pointer"),
                ));
                painter.circle_stroke(position, 9., egui::Stroke::new(2.5, egui::Color32::WHITE));
                painter.circle_filled(position, 3., egui::Color32::from_rgb(100, 230, 200));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn has_video_image(output: &egui::FullOutput) -> bool {
        fn image(shape: &egui::Shape) -> bool {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().any(image),
                _ => shape.texture_id() != egui::TextureId::default(),
            }
        }
        output.shapes.iter().any(|shape| image(&shape.shape))
    }
    #[test]
    #[ignore = "Explicit synthetic video test: separate desktop/VR egui contexts and shared-state contention; no microphone or VR runtime"]
    fn vr_preview_stays_visible_when_desktop_state_is_busy() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vsm-vr-preview-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let core = vsm_app::AppCore::open(vsm_app::AppOptions {
            settings_path: root.join("settings.json"),
            recordings_root: root.join("takes"),
            fixture: serde_json::Value::Null,
        })?;
        core.execute(vsm_app::AppCommand::ConfigureVideo(serde_json::json!({"enabled":true,"sender_name":"__vsm_test_pattern","fps":30,"follow_spout_recording":false}))).map_err(anyhow::Error::msg)?;
        let client = AppClient::start(core.clone())?;
        let mut vr = Panel::new();
        vr.movable = true;
        let desktop_context = egui::Context::default();
        vsm_ui::configure(&desktop_context, vsm_ui::JAPANESE_FONT);
        let mut desktop = vsm_ui::StudioUi::default();
        let mut draw_desktop = |page| {
            desktop.page = page;
            let mut output = desktop_context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1120., 800.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    desktop.show(
                        ui,
                        &client,
                        &vsm_app::playback::PlaybackSnapshot::default(),
                        None,
                    );
                },
            );
            let video = has_video_image(&output);
            output.textures_delta.clear();
            video
        };
        let result = (|| -> Result<()> {
            // Initialize the desktop, then leave its video page as in the report.
            draw_desktop(vsm_ui::Page::Settings);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let desktop_video = draw_desktop(vsm_ui::Page::Settings);
                let mut output = vr.frame(&client, vec![]);
                let vr_video = has_video_image(&output);
                output.textures_delta.clear();
                if !desktop_video && vr_video && client.preview_frame().is_some() {
                    break;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "Synthetic VR preview did not become ready"
                );
                thread::sleep(Duration::from_millis(5));
            }
            for page in [vsm_ui::Page::Settings, vsm_ui::Page::Library] {
                // Periodic status/library work may own Studio while video's
                // independent receiver continues producing camera frames.
                let guard = core.state().lock().unwrap();
                for frame in 0..12 {
                    anyhow::ensure!(
                        !draw_desktop(page),
                        "The desktop must not display the camera in this reproduction"
                    );
                    let mut output = vr.frame(&client, vec![]);
                    let visible = has_video_image(&output);
                    output.textures_delta.clear();
                    anyhow::ensure!(
                        visible,
                        "VR preview became black during desktop state access ({page:?}, frame {frame}); shared frame present={}",
                        client.preview_frame().is_some()
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                drop(guard);
            }
            Ok(())
        })();
        let _ = client.send(vsm_app::AppCommand::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !client.snapshot().closed && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        drop((vr, desktop, desktop_context, client, core));
        let _ = std::fs::remove_dir_all(root);
        result
    }
    struct PanelTest {
        panel: Panel,
        pointer: input::Pointer,
        client: AppClient,
        root: PathBuf,
        time: f64,
    }
    impl PanelTest {
        fn new() -> Result<Self> {
            let root = std::env::temp_dir().join(format!(
                "vsm-vr-click-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos(),
            ));
            std::fs::create_dir_all(&root)?;
            let events = root.join("events.jsonl");
            let snapshot = |address: &str, value: serde_json::Value, at: i64, kind: &str| {
                serde_json::json!({"kind":"snapshot", "address":address, "receive_time_ns":at, "request_start_ns":at.saturating_sub(1).max(0),
                    "body":serde_json::json!({"FULL_PATH":address,"TYPE":kind,"ACCESS":1,"VALUE":[value]}).to_string()}).to_string()
            };
            let mut rows = vec![
                snapshot("/avatar/parameters/MuteSelf", serde_json::json!(false), 0, "F"),
                snapshot("/avatar/parameters/VBS/Ref/ProbeVersion", serde_json::json!(2), 0, "i"),
                // OSC /usercamera/Pose, six floats: (0, 1.6, 0, 0, 0, 0).
                serde_json::json!({"kind":"udp", "receive_time_ns":100_000_000, "datagram_base64":"L3VzZXJjYW1lcmEvUG9zZQAAAAAsZmZmZmZmAAAAAAA/zMzNAAAAAAAAAAAAAAAAAAAAAA=="}).to_string(),
            ];
            for step in 1..=200 {
                for (axis, value) in [("x", 0.75_f64), ("y", 1.6), ("z", 0.5)] {
                    let address = format!("/avatar/parameters/VBS/Ref/mouth/p/{axis}");
                    rows.push(snapshot(
                        &address,
                        serde_json::json!(1. - value.abs() / 1000.),
                        step * 100_000_000,
                        "f",
                    ));
                    rows.push(snapshot(
                        &(address + "+"),
                        serde_json::json!(2. * value / 1000.),
                        step * 100_000_000,
                        "f",
                    ));
                }
            }
            std::fs::write(&events, rows.join("\n") + "\n")?;
            let core = vsm_app::AppCore::open(vsm_app::AppOptions {
                settings_path: root.join("settings.json"),
                recordings_root: root.join("takes"),
                fixture: serde_json::json!({"fixture":true, "fixture_events_path":events, "seconds":0, "follow_vrchat_mute":false}),
            })?;
            // Never route synthetic monitor audio to an actual output device.
            let mut config =
                vsm_app::studio_status(&core).map_err(anyhow::Error::msg)?["config"].clone();
            config["monitor_endpoint"] = serde_json::json!("__vsm_vr_no_output");
            core.execute(vsm_app::AppCommand::Configure(config))
                .map_err(anyhow::Error::msg)?;
            let client = AppClient::start(core)?;
            let mut harness = Self {
                panel: Panel::new(),
                pointer: Default::default(),
                client,
                root,
                time: 0.,
            };
            harness.panel.movable = true;
            for _ in 0..3 {
                harness.frame(vec![], 0.02);
            }
            Ok(harness)
        }
        fn frame(&mut self, events: Vec<egui::Event>, dt: f64) {
            self.time += dt;
            self.panel.start = Instant::now() - Duration::from_secs_f64(self.time);
            let mut output = self.panel.frame(&self.client, events);
            output.textures_delta.clear();
        }
        fn point(&mut self, pos: Option<egui::Pos2>, pressed: bool, dt: f64) {
            let events = self.pointer.update(pos, pressed, 0.);
            self.frame(events, dt);
        }
        fn command(&self, command: vsm_app::AppCommand) -> Result<serde_json::Value> {
            let pending = self.client.send(command).map_err(anyhow::Error::msg)?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(reply) = pending.try_recv() {
                    return reply.result.map_err(anyhow::Error::msg);
                }
                anyhow::ensure!(Instant::now() < deadline, "Fixture command timed out");
                thread::sleep(Duration::from_millis(5));
            }
        }
        fn click(&mut self, control: &str, duration: f64, movement: egui::Vec2) {
            assert_eq!(
                self.panel.ui.enabled_controls.get(control),
                Some(&true),
                "{control} is disabled"
            );
            let rect = self.panel.ui.controls[control];
            let pos = rect.center();
            let moved = pos + movement;
            assert!(rect.contains(moved));
            self.point(Some(pos), false, 0.02);
            self.point(Some(pos), true, 0.02);
            for step in 0..12 {
                let sign = if step % 2 == 0 { -1. } else { 1. };
                let ray = pos + movement * sign;
                self.point(Some(ray), true, duration / 12.);
                assert_eq!(
                    self.panel.clicks.position,
                    Some(ray),
                    "The displayed cursor must follow the raw ray"
                );
            }
            self.point(Some(moved), false, 0.02);
        }
        fn until(&mut self, predicate: impl Fn(&vsm_app::AppSnapshot) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.frame(vec![], 0.02);
                let snapshot = self.client.snapshot();
                if predicate(&snapshot) && !self.panel.ui.busy() {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "Overlay action timed out: {}; input={}, recording={}; engine={}",
                    self.panel.ui.message,
                    snapshot.capabilities.input_active,
                    snapshot.capabilities.recording,
                    snapshot.status["engine"],
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    impl Drop for PanelTest {
        fn drop(&mut self) {
            let _ = self.client.send(vsm_app::AppCommand::Shutdown);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.client.snapshot().closed && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    fn vr_overlay_buttons_accept_a_held_trigger_with_aim_jitter() -> Result<()> {
        let mut test = PanelTest::new()?;
        let jitter = egui::vec2(10., 4.);
        test.click("input", 1.2, jitter);
        test.until(|state| state.capabilities.input_active && state.capabilities.can_start);
        test.click("monitor", 1.2, jitter);
        test.until(|state| state.status["monitor_enabled"] == true);
        test.click("monitor", 1.2, jitter);
        test.until(|state| state.status["monitor_enabled"] == false);
        test.click("record", 1.2, jitter);
        test.until(|state| state.capabilities.recording);
        assert!(!test.panel.ui.enabled_controls["mode_audio"]);
        assert!(!test.panel.ui.enabled_controls["mode_video"]);
        thread::sleep(Duration::from_millis(100));
        test.click("record", 1.2, jitter);
        test.until(|state| !state.capabilities.recording && !state.capabilities.saving);
        let rows = test.command(vsm_app::AppCommand::Recordings)?;
        assert_eq!(
            rows.as_array().unwrap().len(),
            1,
            "One press/release must produce exactly one take"
        );
        test.click("input", 1.2, jitter);
        test.until(|state| {
            !state.capabilities.input_active && state.status["input_stopping"] != true
        });
        Ok(())
    }
    #[test]
    fn vr_overlay_switches_capture_mode_and_syncs_with_desktop() -> Result<()> {
        use vsm_app::{AppCommand, VideoSetting};
        use vsm_ui::Page;

        let mut test = PanelTest::new()?;
        test.command(AppCommand::ConfigureVideo(serde_json::json!({
            "enabled": false, "sender_name": "__vsm_test_pattern",
            "follow_spout_recording": true, "audio_offset_ms": 120,
        })))?;
        let context = egui::Context::default();
        vsm_ui::configure(&context, vsm_ui::JAPANESE_FONT);
        let mut desktop = vsm_ui::StudioUi::default();
        let draw_desktop = |desktop: &mut vsm_ui::StudioUi, client: &AppClient, events| {
            context
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1120., 800.),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        desktop.show(ui, client, &Default::default(), None);
                    },
                )
                .textures_delta
                .clear();
        };
        draw_desktop(&mut desktop, &test.client, vec![]);
        assert_eq!(desktop.page, Page::Audio);

        let jitter = egui::vec2(10., 4.);
        test.click("mode_video", 1.2, jitter);
        test.until(|state| state.status["video"]["enabled"] == true);
        draw_desktop(&mut desktop, &test.client, vec![]);
        assert_eq!(desktop.page, Page::Video);

        test.command(AppCommand::SetVideoSetting(VideoSetting::AudioOffsetMs(
            140,
        )))?;
        let pos = desktop.controls["page_audio"].center();
        for pressed in [true, false] {
            draw_desktop(
                &mut desktop,
                &test.client,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        test.until(|state| state.status["video"]["enabled"] == false);
        draw_desktop(&mut desktop, &test.client, vec![]);
        assert_eq!(desktop.page, Page::Audio);

        desktop.page = Page::Settings;
        test.click("mode_video", 1.2, jitter);
        test.until(|state| state.status["video"]["enabled"] == true);
        draw_desktop(&mut desktop, &test.client, vec![]);
        assert_eq!(desktop.page, Page::Settings);
        test.click("mode_audio", 1.2, jitter);
        test.until(|state| state.status["video"]["enabled"] == false);

        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(test.root.join("video.json"))?)?;
        assert_eq!(saved["enabled"], false);
        assert_eq!(saved["sender_name"], "__vsm_test_pattern");
        assert_eq!(saved["follow_spout_recording"], true);
        assert_eq!(saved["audio_offset_ms"], 140);
        Ok(())
    }
    #[test]
    fn vr_overlay_button_cancels_on_leaving_tracking_loss_or_disabling() -> Result<()> {
        let mut test = PanelTest::new()?;
        let rect = test.panel.ui.controls["input"];
        let pos = rect.center();
        test.point(Some(pos), false, 0.02);
        test.point(Some(pos), true, 0.02);
        test.point(Some(pos + egui::vec2(10., 4.)), true, 1.2);
        assert!(
            !test.panel.ui.busy(),
            "A held trigger must not activate before release"
        );
        assert!(!test.client.snapshot().capabilities.input_active);
        test.point(Some(egui::pos2(rect.right() + 2., pos.y)), true, 0.02);
        test.point(Some(pos), true, 0.02);
        test.point(Some(pos), false, 0.02);
        assert!(
            !test.panel.ui.busy(),
            "Leaving a button must cancel even if the ray returns before release"
        );
        assert!(!test.client.snapshot().capabilities.input_active);
        test.point(Some(pos), true, 0.02);
        test.point(None, true, 1.2);
        test.point(Some(pos), true, 0.02);
        test.point(Some(pos), false, 0.02);
        assert!(
            !test.panel.ui.busy(),
            "Tracking recovery must not complete an old click"
        );
        assert!(!test.client.snapshot().capabilities.input_active);
        test.click("input", 0.15, egui::vec2(10., 4.));
        test.until(|state| state.capabilities.input_active);
        let monitor = test.panel.ui.controls["monitor"].center();
        test.point(Some(monitor), false, 0.02);
        test.point(Some(monitor), true, 0.02);
        // A PC-side input change can disable the VR control while it is held.
        test.command(vsm_app::AppCommand::SetInput(false))?;
        test.until(|state| {
            !state.capabilities.input_active && state.status["input_stopping"] != true
        });
        test.point(Some(monitor), false, 0.02);
        assert!(
            !test.panel.ui.busy(),
            "A disabled control must not send its old action on release"
        );
        assert!(test.panel.ui.message.is_empty());
        assert_eq!(test.client.snapshot().status["monitor_enabled"], false);
        Ok(())
    }
    #[test]
    fn vr_overlay_gain_drag_uses_live_ray_positions() -> Result<()> {
        let mut test = PanelTest::new()?;
        let rect = test.panel.ui.controls["gain"];
        let start = rect.center();
        let end = egui::pos2(rect.left() + rect.width() * 0.2, start.y);
        test.point(Some(start), false, 0.02);
        test.point(Some(start), true, 0.02);
        test.point(Some(end), true, 1.2);
        assert_eq!(
            test.panel
                .context
                .input(|input| input.pointer.interact_pos()),
            Some(end)
        );
        assert_eq!(test.panel.clicks.position, Some(end));
        test.point(Some(end), false, 0.02);
        test.until(|state| {
            state.status["config"]["gain_db"]
                .as_f64()
                .is_some_and(|gain| (-60.0..-30.0).contains(&gain))
        });
        Ok(())
    }
    #[test]
    #[ignore = "Explicit native encoder test with synthetic audio/video and an isolated settings folder; no VR runtime or microphone"]
    fn vr_overlay_video_buttons_record_synthetic_frames() -> Result<()> {
        let mut test = PanelTest::new()?;
        test.command(vsm_app::AppCommand::ConfigureVideo(serde_json::json!({
            "enabled": false, "sender_name": "__vsm_test_pattern", "fps":30, "follow_spout_recording":false,
        })))?;
        let jitter = egui::vec2(10., 4.);
        test.click("mode_video", 1.2, jitter);
        test.until(|state| {
            state.status["video"]["enabled"] == true
                && state.status["video"]["connection"]["active"] == true
        });
        test.click("input", 1.2, jitter);
        test.until(|state| {
            state.capabilities.can_start && state.status["engine"]["pose_ready"] == true
        });
        test.click("record", 1.2, jitter);
        test.until(|state| state.capabilities.recording);
        thread::sleep(Duration::from_millis(300));
        test.click("record", 1.2, jitter);
        test.until(|state| !state.capabilities.recording && !state.capabilities.saving);
        let state = test.client.snapshot();
        let saved = &state.status["video"]["status"];
        anyhow::ensure!(saved["state"] == "saved", "Video did not save: {saved}");
        anyhow::ensure!(
            saved["frames"].as_u64().unwrap_or(0) > 0,
            "Video contains no frames"
        );
        anyhow::ensure!(
            std::path::Path::new(saved["path"].as_str().unwrap()).is_file(),
            "Saved video is missing"
        );
        test.click("mode_audio", 1.2, jitter);
        test.until(|state| state.status["video"]["enabled"] == false);
        test.click("input", 1.2, jitter);
        test.until(|state| {
            !state.capabilities.input_active && state.status["input_stopping"] != true
        });
        Ok(())
    }
    #[test]
    fn overlays_are_opt_in_and_bad_tap_intervals_are_bounded() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.hand, Hand::Left);
        settings.double_tap_ms = u32::MAX;
        settings.button = SummonButton::Menu;
        settings.hand = Hand::Right;
        settings.normalize();
        assert_eq!(settings.double_tap_ms, 800);
        assert_eq!(settings.hand, Hand::Left);
    }
    #[test]
    #[ignore = "explicit Vulkan GPU test; no runtime, headset, microphone or capture"]
    fn offscreen_vulkan_draws_shared_japanese_controls() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vsm-vr-gpu-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let core = vsm_app::AppCore::open(vsm_app::AppOptions {
            settings_path: root.join("settings.json"),
            recordings_root: root.join("takes"),
            fixture: serde_json::Value::Null,
        })?;
        let client = AppClient::start(core)?;
        let instance = gpu::Instance::create(&[])?;
        let physical = unsafe { instance.raw.enumerate_physical_devices()? }
            .into_iter()
            .find(|physical| gpu::graphics_family(&instance.raw, *physical).is_ok())
            .ok_or_else(|| anyhow::anyhow!("No Vulkan graphics device"))?;
        let device = gpu::Device::create(instance, physical, &[])?;
        eprintln!("Offscreen overlay GPU: {}", device.name());
        let mut painter = gpu::Painter::new(
            device,
            ash::vk::Format::R8G8B8A8_UNORM,
            ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            [WIDTH, FLOATING_HEIGHT],
        )?;
        let target = gpu::Target::owned(&painter)?;
        let mut panel = Panel::new();
        panel.movable = true;
        for _ in 0..3 {
            let output = panel.frame(&client, vec![]);
            painter.draw(&target, &panel.context, output)?;
        }
        let mut ui_ms = Vec::new();
        let mut draw_ms = Vec::new();
        for frame in 0..120 {
            let start = Instant::now();
            let output = panel.frame(
                &client,
                vec![egui::Event::PointerMoved(egui::pos2(
                    40. + frame as f32,
                    40.,
                ))],
            );
            ui_ms.push(start.elapsed().as_secs_f64() * 1000.);
            let start = Instant::now();
            painter.draw(&target, &panel.context, output)?;
            draw_ms.push(start.elapsed().as_secs_f64() * 1000.);
        }
        for (name, mut samples) in [("UI", ui_ms), ("tessellation + Vulkan", draw_ms)] {
            samples.sort_by(f64::total_cmp);
            eprintln!(
                "Overlay timing {name}: mean {:.3} ms, p95 {:.3} ms ({} frames)",
                samples.iter().sum::<f64>() / samples.len() as f64,
                samples[samples.len() * 95 / 100],
                samples.len(),
            );
        }
        let mut video = vsm_ui::VideoTexture::default();
        let frames = [
            Arc::new(vec![80; 1920 * 1080 * 4]),
            Arc::new(vec![160; 1920 * 1080 * 4]),
        ];
        let mut conversions = Vec::new();
        let mut uploads = Vec::new();
        let mut stages = [Duration::ZERO; 3];
        for frame in 0..60 {
            let start = Instant::now();
            video.update(
                &panel.context,
                Some(vsm_video::VideoFrame {
                    width: 1920,
                    height: 1080,
                    qpc_ns: frame as i64,
                    bgra: frames[frame % 2].clone(),
                }),
            );
            conversions.push(start.elapsed().as_secs_f64() * 1000.);
            let output = panel.frame(&client, vec![]);
            let start = Instant::now();
            painter.draw(&target, &panel.context, output)?;
            uploads.push(start.elapsed().as_secs_f64() * 1000.);
            for (total, timing) in stages.iter_mut().zip(painter.timings) {
                *total += timing;
            }
        }
        for (name, mut samples) in [
            ("1080p preview conversion", conversions),
            ("preview upload + draw", uploads),
        ] {
            samples.sort_by(f64::total_cmp);
            eprintln!(
                "Overlay timing {name}: mean {:.3} ms, p95 {:.3} ms",
                samples.iter().sum::<f64>() / samples.len() as f64,
                samples[samples.len() * 95 / 100]
            );
        }
        eprintln!(
            "Preview draw stages (tessellate, texture upload, submit + wait): {:?}",
            stages.map(|duration| duration.as_secs_f64() * 1000. / 60.)
        );
        assert!(panel.ui.controls["record"].max.y < HEIGHT as f32);
        assert!(panel.ui.controls["monitor"].max.x < WIDTH as f32);
        let handle = panel.ui.controls["move_panel"];
        assert!(handle.min.y > HEIGHT as f32);
        assert!(handle.max.y < FLOATING_HEIGHT as f32);
        let pixels = painter.readback_for_test(&target)?;
        assert_eq!(pixels.len(), WIDTH as usize * FLOATING_HEIGHT as usize * 4);
        let alpha = |x: u32, y: u32| pixels[((y * WIDTH + x) * 4 + 3) as usize];
        assert_eq!(
            alpha(WIDTH / 2, HEIGHT - 2),
            255,
            "The main panel remains opaque"
        );
        assert_eq!(
            alpha(16, HEIGHT + GRAB_FOOTER / 2),
            0,
            "The footer outside the bar must be transparent"
        );
        assert_eq!(
            alpha(WIDTH / 2, HEIGHT + 8),
            0,
            "The gap below the panel must be transparent"
        );
        assert!(
            (80..=120).contains(&alpha(WIDTH / 2, HEIGHT + GRAB_FOOTER / 2)),
            "The grab bar must retain its translucent alpha"
        );
        if let Some(path) = std::env::var_os("VSM_VR_CHECK_OUTPUT") {
            image::save_buffer(
                path,
                &pixels,
                WIDTH,
                FLOATING_HEIGHT,
                image::ColorType::Rgba8,
            )?;
        }
        eprintln!(
            "Readback: brightest component {}, white pixels {}",
            pixels
                .chunks_exact(4)
                .flat_map(|pixel| pixel[..3].iter())
                .max()
                .unwrap(),
            pixels
                .chunks_exact(4)
                .filter(|pixel| pixel[0] > 150 && pixel[1] > 150 && pixel[2] > 150)
                .count()
        );
        assert!(
            pixels
                .chunks_exact(4)
                .filter(|pixel| pixel[0] > 120 && pixel[1] > 120 && pixel[2] > 120)
                .count()
                > 1000,
            "Japanese controls must be rendered, not just the clear color"
        );
        client
            .send(vsm_app::AppCommand::Shutdown)
            .map_err(anyhow::Error::msg)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !client.snapshot().closed && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::ensure!(client.snapshot().closed, "Core shutdown timed out");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
