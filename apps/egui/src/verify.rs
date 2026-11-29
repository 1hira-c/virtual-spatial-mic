//! Opt-in native UI verification. Requires isolated settings and synthetic
//! capture/events; pointer events enter egui's normal input/hit-testing path.
use super::*;
use serde_json::json;
use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};

pub struct Verify {
    root: PathBuf,
    stage: u32,
    entered: Instant,
    started: Instant,
    events: VecDeque<Vec<egui::Event>>,
    screenshot: Option<&'static str>,
    pictures: HashSet<&'static str>,
    finished: bool,
    port_invalid_entered: bool,
    port_valid_entered: bool,
    channels_opened: Option<Instant>,
}
impl Verify {
    pub fn new(root: PathBuf) -> Result<Self> {
        anyhow::ensure!(
            !root.join("report.json").exists(),
            "Verification output must be new"
        );
        std::fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            stage: 0,
            entered: Instant::now(),
            started: Instant::now(),
            events: VecDeque::new(),
            screenshot: None,
            pictures: HashSet::new(),
            finished: false,
            port_invalid_entered: false,
            port_valid_entered: false,
            channels_opened: None,
        })
    }
    pub fn input(&mut self, input: &mut egui::RawInput) {
        for event in &input.events {
            if let egui::Event::Screenshot { image, .. } = event
                && let Some(name) = self.screenshot.take()
            {
                let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                match image::save_buffer(
                    self.root.join(format!("{name}.png")),
                    &rgba,
                    image.size[0] as u32,
                    image.size[1] as u32,
                    image::ColorType::Rgba8,
                ) {
                    Ok(()) => {
                        self.pictures.insert(name);
                    }
                    Err(error) => eprintln!("Screenshot: {error}"),
                }
            }
        }
        if let Some(events) = self.events.pop_front() {
            input.events.extend(events);
        }
    }
    fn point(&mut self, gui: &StudioUi, key: &'static str, pressed: Option<bool>) -> bool {
        if gui.enabled_controls.get(key) != Some(&true) {
            return false;
        }
        let Some(rect) = gui.controls.get(key) else {
            return false;
        };
        let pos = rect.center();
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
        }
        self.events.push_back(events);
        true
    }
    fn click(&mut self, gui: &StudioUi, key: &'static str) -> bool {
        self.point(gui, key, Some(true)) && self.point(gui, key, Some(false))
    }
    fn edit_text(&mut self, gui: &StudioUi, key: &'static str, value: &str) -> bool {
        if !self.click(gui, key) {
            return false;
        }
        let select_all = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        for (key, modifiers) in [
            (egui::Key::A, select_all),
            (egui::Key::Enter, egui::Modifiers::default()),
        ] {
            if key == egui::Key::Enter {
                self.events.push_back(vec![egui::Event::Text(value.into())]);
            }
            self.events.push_back(
                [true, false]
                    .into_iter()
                    .map(|pressed| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    })
                    .collect(),
            );
        }
        true
    }
    fn advance(&mut self) {
        self.stage += 1;
        self.entered = Instant::now();
        eprintln!("Native UI verification stage {}", self.stage);
    }
    fn picture(&mut self, ctx: &egui::Context, name: &'static str) {
        self.screenshot = Some(name);
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
    }
    fn finish(&mut self, client: &AppClient, error: Option<String>) {
        self.finished = true;
        let report = json!({"success":error.is_none(),"error":error,"stage":self.stage,
            "seconds":self.started.elapsed().as_secs_f64(),"screenshots":self.pictures,
            "scope":"Native egui pointer interaction; synthetic audio and video; no microphone, VRChat or HMD",
            "status":client.snapshot()});
        let _ = std::fs::write(
            self.root.join("report.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        );
        let _ = client.send(AppCommand::Shutdown);
    }
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        gui: &StudioUi,
        client: &AppClient,
        player: &Playback,
    ) {
        if self.finished {
            return;
        }
        ctx.request_repaint();
        if self.entered.elapsed() > Duration::from_secs(30)
            || self.started.elapsed() > Duration::from_secs(150)
        {
            self.finish(
                client,
                Some(format!(
                    "Timeout at stage {}: {} / {}",
                    self.stage,
                    gui.message,
                    player.snapshot().error
                )),
            );
            return;
        }
        if !self.events.is_empty()
            || self.screenshot.is_some()
            || self.stage > 0 && self.entered.elapsed() < Duration::from_millis(300)
        {
            return;
        }
        let state = client.snapshot();
        let cap = &state.capabilities;
        let seconds = self.entered.elapsed().as_secs_f64();
        let stage = self.stage;
        match stage {
            0 if !gui.busy() && self.click(gui, "input") => self.advance(),
            1 if cap.input_active && !gui.busy() && self.click(gui, "record") => self.advance(),
            2 if cap.recording => {
                if seconds > 0.7
                    && state.status["engine"]["pose_ready"] == true
                    && !self.pictures.contains("audio")
                {
                    self.picture(ctx, "audio");
                } else if seconds > 1.5
                    && self.pictures.contains("audio")
                    && !gui.busy()
                    && self.click(gui, "record")
                {
                    self.advance();
                }
            }
            3 if !cap.recording && !cap.saving && !gui.busy() && self.click(gui, "page_video") => {
                self.advance()
            }
            4 if state.status["video"]["enabled"] == true
                && !gui.busy()
                && self.click(gui, "record") =>
            {
                self.advance()
            }
            5 if state.status["video"]["status"]["active"] == true => {
                if seconds > 0.7 && !self.pictures.contains("video") {
                    self.picture(ctx, "video");
                } else if seconds > 1.5 && !gui.busy() && self.click(gui, "record") {
                    self.advance();
                }
            }
            6 if !cap.recording && !cap.saving && !gui.busy() && self.click(gui, "input") => {
                self.advance()
            }
            7 if !cap.input_active && !gui.busy() && self.click(gui, "page_library") => {
                self.advance()
            }
            8 if gui.page == vsm_ui::Page::Library && !gui.busy() && self.click(gui, "take") => {
                self.advance()
            }
            9 if player.snapshot().loaded && !gui.busy() && self.click(gui, "play") => {
                let _ = player.command(PlaybackCommand::Mix {
                    microphone: true,
                    game: true,
                    volume: 0.,
                });
                self.advance();
            }
            10 if player.snapshot().position > 0.2 => {
                if !self.pictures.contains("library") {
                    self.picture(ctx, "library");
                } else if self.click(gui, "seek") {
                    self.advance();
                }
            }
            11 if player.snapshot().position > 0.65 && self.click(gui, "page_settings") => {
                self.advance()
            }
            12 if gui.page == vsm_ui::Page::Settings => {
                if !self.pictures.contains("channels") {
                    if gui.controls.contains_key("input_channel_2") {
                        if self
                            .channels_opened
                            .is_some_and(|opened| opened.elapsed() > Duration::from_millis(250))
                        {
                            self.picture(ctx, "channels");
                        }
                    } else if self.click(gui, "input_channel") {
                        self.channels_opened = Some(Instant::now());
                    }
                } else if gui.controls.contains_key("input_channel_2") {
                    self.click(gui, "input_channel_2");
                } else if !self.pictures.contains("settings") {
                    self.picture(ctx, "settings");
                } else if !player.snapshot().playing && self.click(gui, "settings_vr") {
                    self.advance();
                }
            }
            13 if gui.page == vsm_ui::Page::Settings => {
                if !self.pictures.contains("vr") {
                    self.picture(ctx, "vr");
                } else if self.click(gui, "settings_obs") {
                    self.advance();
                }
            }
            14 if gui.page == vsm_ui::Page::Settings => {
                if !self.port_invalid_entered {
                    self.port_invalid_entered = self.edit_text(gui, "obs_port", "0");
                } else if !self.pictures.contains("obs_port_invalid") {
                    if gui.enabled_controls.get("obs_save") == Some(&false) {
                        self.picture(ctx, "obs_port_invalid");
                    }
                } else if !self.port_valid_entered {
                    self.port_valid_entered = self.edit_text(gui, "obs_port", "4456");
                } else if !self.pictures.contains("obs")
                    && gui.enabled_controls.get("obs_save") == Some(&true)
                {
                    self.picture(ctx, "obs");
                } else if self.click(gui, "settings_save") {
                    self.advance();
                }
            }
            15 if gui.page == vsm_ui::Page::Settings => {
                if !self.pictures.contains("save") {
                    self.picture(ctx, "save");
                } else if self.point(gui, "config_save", None) {
                    self.advance();
                }
            }
            16 => {
                if !self.pictures.contains("save_hover") {
                    self.picture(ctx, "save_hover");
                } else if self.point(gui, "config_save", Some(true)) {
                    self.advance();
                }
            }
            17 => {
                if !self.pictures.contains("save_pressed") {
                    self.picture(ctx, "save_pressed");
                } else if self.point(gui, "config_save", Some(false)) {
                    self.advance();
                }
            }
            18 if gui.controls.contains_key("config_saved") => {
                if !self.pictures.contains("save_done") {
                    self.picture(ctx, "save_done");
                } else if self.click(gui, "settings_obs") {
                    self.advance();
                }
            }
            19 if self.click(gui, "obs_save") => self.advance(),
            20 if gui.controls.contains_key("obs_saved") => {
                if !self.pictures.contains("obs_saved") {
                    self.picture(ctx, "obs_saved");
                } else {
                    let saved = [
                        ("settings.json", "channel", json!(1)),
                        ("obs-link.json", "port", json!(4456)),
                    ]
                    .iter()
                    .all(|(name, field, expected)| {
                        std::fs::read(self.root.join(name))
                            .ok()
                            .and_then(|bytes| {
                                serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                            })
                            .is_some_and(|value| value[*field] == *expected)
                    });
                    let complete = [
                        "audio",
                        "video",
                        "library",
                        "settings",
                        "vr",
                        "obs",
                        "save",
                        "save_hover",
                        "save_pressed",
                        "save_done",
                        "obs_saved",
                        "channels",
                        "obs_port_invalid",
                    ]
                    .iter()
                    .all(|name| self.pictures.contains(name));
                    self.finish(
                        client,
                        if complete && saved {
                            None
                        } else {
                            Some("Verification screenshots or saved settings are incomplete".into())
                        },
                    );
                }
            }
            _ => {}
        }
    }
}
