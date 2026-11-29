//! Shared desktop/VR widgets. Host windows and GPU APIs stay outside this crate.
pub use egui;
mod capture;
pub mod design;
mod desktop;
mod library;
mod settings;
pub static JAPANESE_FONT: &[u8] = include_bytes!("../assets/NotoSansCJK-Regular.ttc");
use egui::{Color32, RichText, TextureHandle, TextureOptions, Vec2};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use vsm_app::{
    AppClient, AppCommand, AppSnapshot, MediaKind, PendingCommand, VideoSetting,
    playback::{PlaybackCommand, PlaybackSnapshot},
};
use vsm_video::VideoFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Audio,
    Video,
    Library,
    Settings,
}
pub enum HostAction {
    ChooseFolder(&'static str),
    Reveal(PathBuf),
    Playback(PlaybackCommand),
    Rename { path: String, name: String },
}

#[derive(Default)]
pub struct VideoTexture {
    texture: Option<TextureHandle>,
    data: Option<Arc<Vec<u8>>>,
}
impl VideoTexture {
    pub fn update(&mut self, ctx: &egui::Context, frame: Option<VideoFrame>) {
        let Some(frame) = frame else {
            self.texture = None;
            self.data = None;
            return;
        };
        if self
            .data
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &frame.bgra))
        {
            return;
        }
        let (width, height) = (frame.width as usize, frame.height as usize);
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || frame.bgra.len() != width * height * 4
        {
            return;
        }
        let scale = (960. / width.max(height) as f64).min(1.);
        let (w, h) = (
            (width as f64 * scale).max(1.) as usize,
            (height as f64 * scale).max(1.) as usize,
        );
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let source = ((y * height / h) * width + x * width / w) * 4;
                pixels.push(Color32::from_rgb(
                    frame.bgra[source + 2],
                    frame.bgra[source + 1],
                    frame.bgra[source],
                ));
            }
        }
        let image = egui::ColorImage::new([w, h], pixels);
        if let Some(texture) = &mut self.texture {
            if texture.size() == [w, h] {
                // Reuse the GPU image and descriptor for ordinary video frames.
                texture.set_partial([0, 0], image, TextureOptions::LINEAR);
            } else {
                texture.set(image, TextureOptions::LINEAR);
            }
        } else {
            self.texture = Some(ctx.load_texture("vsm-video", image, TextureOptions::LINEAR));
        }
        self.data = Some(frame.bgra);
    }
    pub fn show(&self, ui: &mut egui::Ui, height: f32) {
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), height),
            egui::Sense::hover(),
        );
        ui.painter()
            .rect_filled(rect, 10., Color32::from_rgb(9, 12, 17));
        if let Some(texture) = &self.texture {
            let size = texture.size_vec2();
            let factor = (rect.width() / size.x).min(rect.height() / size.y);
            let image = egui::Rect::from_center_size(rect.center(), size * factor);
            ui.painter().add(
                egui::epaint::RectShape::filled(image, 10., Color32::WHITE).with_texture(
                    texture.id(),
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                ),
            );
        } else {
            design::Icon::Video.paint(
                ui.painter(),
                egui::Rect::from_center_size(rect.center(), Vec2::splat(38.)),
                design::LINE,
            );
        }
        ui.painter().rect_stroke(
            rect,
            10.,
            egui::Stroke::new(1., design::LINE),
            egui::StrokeKind::Inside,
        );
    }
}

pub fn configure(ctx: &egui::Context, font_collection: &'static [u8]) {
    let mut fonts = egui::FontDefinitions::default();
    let japanese = egui::FontData::from_static(font_collection);
    let mut japanese_monospace = japanese.clone();
    japanese_monospace.index = 5; // Noto Sans Mono CJK JP, with matching vertical metrics.
    fonts
        .font_data
        .insert("japanese".into(), Arc::new(japanese));
    fonts
        .font_data
        .insert("japanese-monospace".into(), Arc::new(japanese_monospace));
    // Use the same faces for Latin and Japanese. Fallback-only CJK gets
    // vertically centered against Ubuntu/Hack's different ascent/descent boxes.
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "japanese".into());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .insert(0, "japanese-monospace".into());
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = design::BACKGROUND;
        style.visuals.window_fill = design::SURFACE;
        style.visuals.extreme_bg_color = design::BACKGROUND;
        style.visuals.faint_bg_color = design::SURFACE;
        style.visuals.weak_text_color = Some(design::MUTED);
        style.visuals.selection.bg_fill = design::BLUE_BG;
        style.visuals.selection.stroke = egui::Stroke::new(1., design::BLUE);
        style.visuals.widgets.noninteractive.fg_stroke.color = design::TEXT;
        style.visuals.widgets.noninteractive.bg_stroke.color = design::LINE;
        for visual in [
            &mut style.visuals.widgets.inactive,
            &mut style.visuals.widgets.hovered,
            &mut style.visuals.widgets.active,
            &mut style.visuals.widgets.open,
        ] {
            visual.bg_fill = design::RAISED;
            visual.weak_bg_fill = design::RAISED;
            visual.bg_stroke = egui::Stroke::new(1., design::LINE);
            visual.corner_radius = egui::CornerRadius::same(7);
            visual.fg_stroke.color = design::TEXT;
            visual.expansion = 0.;
        }
        style.visuals.widgets.hovered.bg_fill = design::HOVERED;
        style.visuals.widgets.hovered.weak_bg_fill = design::HOVERED;
        style.visuals.widgets.hovered.bg_stroke.color = design::BLUE.gamma_multiply(0.8);
        style.visuals.widgets.active.bg_fill = design::BLUE_BG;
        style.visuals.widgets.active.weak_bg_fill = design::BLUE_BG;
        style.visuals.widgets.active.bg_stroke = egui::Stroke::new(1.5, design::BLUE);
        style.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
        style.spacing.item_spacing = Vec2::new(10., 10.);
        style.spacing.button_padding = Vec2::new(12., 8.);
        style.spacing.interact_size.y = design::CONTROL_HEIGHT;
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(24.));
        style
            .text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, egui::FontId::monospace(13.));
    });
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

struct Task {
    tag: &'static str,
    generation: u64,
    pending: PendingCommand,
}
struct SaveFeedback {
    tag: &'static str,
    succeeded: bool,
    at: Instant,
}
pub struct StudioUi {
    pub page: Page,
    pub message: String,
    pub enabled_controls: std::collections::HashMap<&'static str, bool>,
    pub controls: std::collections::HashMap<&'static str, egui::Rect>,
    click_regions: Vec<(egui::Id, egui::Rect)>,
    config: Value,
    obs: Value,
    devices: Value,
    rows: Vec<Value>,
    selected: Option<Value>,
    pending: Vec<Task>,
    actions: Vec<HostAction>,
    pub capture: VideoTexture,
    player: VideoTexture,
    initialized: bool,
    library_refresh: Instant,
    prior_saving: bool,
    rename: String,
    render_gain: f64,
    source_mode: String,
    microphone: bool,
    game: bool,
    volume: f32,
    gain: Option<f64>,
    seek: Option<f64>,
    media_generation: u64,
    media_source: Option<PathBuf>,
    media_kind: MediaKind,
    rename_pending: bool,
    settings_tab: u8,
    meters: [capture::Meter; 3],
    last_take_seconds: f64,
    save_feedback: Option<SaveFeedback>,
}
impl Default for StudioUi {
    fn default() -> Self {
        Self {
            page: Page::Audio,
            message: String::new(),
            controls: Default::default(),
            enabled_controls: Default::default(),
            click_regions: Vec::new(),
            config: Value::Null,
            obs: Value::Null,
            devices: Value::Null,
            rows: Vec::new(),
            selected: None,
            pending: Vec::new(),
            actions: Vec::new(),
            capture: Default::default(),
            player: Default::default(),
            initialized: false,
            library_refresh: Instant::now(),
            prior_saving: false,
            rename: String::new(),
            render_gain: -18.,
            source_mode: "auto".into(),
            microphone: true,
            game: true,
            volume: 1.,
            gain: None,
            seek: None,
            media_generation: 0,
            media_source: None,
            media_kind: MediaKind::Processed,
            rename_pending: false,
            settings_tab: 0,
            meters: [capture::Meter::default(); 3],
            last_take_seconds: 0.,
            save_feedback: None,
        }
    }
}
impl StudioUi {
    fn queue(&mut self, client: &AppClient, command: AppCommand, tag: &'static str) {
        if tag != "media" && self.pending.iter().any(|task| task.tag == tag) {
            return;
        }
        let generation = if let AppCommand::Media { kind, .. } = &command {
            self.media_generation += 1;
            self.media_source = None;
            self.media_kind = kind.clone();
            self.seek = None;
            self.player = VideoTexture::default();
            self.actions
                .push(HostAction::Playback(PlaybackCommand::Clear));
            self.media_generation
        } else {
            0
        };
        if matches!(tag, "configure" | "obs") {
            self.save_feedback = None;
            self.message.clear();
        }
        match client.send(command) {
            Ok(pending) => self.pending.push(Task {
                tag,
                generation,
                pending,
            }),
            Err(error) => {
                self.message = error;
                if matches!(tag, "configure" | "obs") {
                    self.save_feedback = Some(SaveFeedback {
                        tag,
                        succeeded: false,
                        at: Instant::now(),
                    });
                }
            }
        }
    }
    pub fn folder_selected(&mut self, client: &AppClient, purpose: &'static str, path: PathBuf) {
        self.queue(
            client,
            AppCommand::ChooseFolder {
                purpose: purpose.into(),
                path,
            },
            "folder",
        );
    }
    pub fn busy(&self) -> bool {
        self.rename_pending
            || self
                .pending
                .iter()
                .any(|t| !["devices", "recordings"].contains(&t.tag))
    }
    /// Enabled click-only controls, clipped to their visible bounds. VR hosts
    /// use these to keep a held trigger attached to its original button.
    pub fn click_regions(&self) -> &[(egui::Id, egui::Rect)] {
        &self.click_regions
    }
    pub fn rename_ready(&mut self, client: &AppClient, path: String, name: String) {
        self.rename_pending = false;
        self.queue(client, AppCommand::Rename { path, name }, "rename");
    }
    pub fn rename_failed(&mut self, error: String) {
        self.rename_pending = false;
        self.message = error;
    }
    fn poll(&mut self, client: &AppClient) {
        let mut finished = Vec::new();
        self.pending.retain(|task| {
            if let Some(reply) = task.pending.try_recv() {
                finished.push((task.tag, task.generation, reply.result));
                false
            } else {
                true
            }
        });
        for (tag, generation, result) in finished {
            if tag == "media" && generation != self.media_generation {
                continue;
            }
            if matches!(tag, "configure" | "obs") {
                self.save_feedback = Some(SaveFeedback {
                    tag,
                    succeeded: result.is_ok(),
                    at: Instant::now(),
                });
            }
            match result {
                Err(error) => {
                    self.message = error;
                    if tag == "gain" {
                        self.gain = None;
                    }
                    if tag == "rename"
                        && let Some(row) = &self.selected
                    {
                        self.queue(
                            client,
                            AppCommand::Media {
                                path: text(&row["directory"]).into(),
                                kind: self.media_kind.clone(),
                            },
                            "media",
                        );
                    }
                }
                Ok(value) => match tag {
                    "devices" => self.devices = value,
                    "gain" => {
                        self.config["gain_db"] = value;
                        self.gain = None;
                    }
                    "recordings" => {
                        self.rows = value.as_array().cloned().unwrap_or_default();
                        if let Some(selected) = &self.selected
                            && let Some(row) = self
                                .rows
                                .iter()
                                .find(|row| row["directory"] == selected["directory"])
                                .cloned()
                        {
                            let reload = self.media_kind == MediaKind::Processed
                                && row["audio_path"] != selected["audio_path"];
                            let path = text(&row["directory"]).into();
                            self.selected = Some(row);
                            if reload {
                                self.queue(
                                    client,
                                    AppCommand::Media {
                                        path,
                                        kind: MediaKind::Processed,
                                    },
                                    "media",
                                );
                            }
                        }
                    }
                    "folder" => {
                        if value["config"].is_object() {
                            self.config = value["config"].clone();
                        }
                        if value["session"].is_object() {
                            self.select(client, value["session"].clone());
                        }
                        self.queue(client, AppCommand::Recordings, "recordings");
                    }
                    "configure" => self.config = value,
                    "mode_audio" => self.page = Page::Audio,
                    "mode_video" => self.page = Page::Video,
                    "rename" => {
                        self.rename = text(&value["name"]).into();
                        let path = text(&value["directory"]).into();
                        self.selected = Some(value);
                        self.queue(
                            client,
                            AppCommand::Media {
                                path,
                                kind: self.media_kind.clone(),
                            },
                            "media",
                        );
                        self.queue(client, AppCommand::Recordings, "recordings");
                    }
                    "reveal" => self
                        .actions
                        .push(HostAction::Reveal(PathBuf::from(text(&value)))),
                    "media" => {
                        self.microphone = true;
                        self.game = true;
                        self.media_source = Some(PathBuf::from(text(&value["path"])));
                        self.actions
                            .push(HostAction::Playback(PlaybackCommand::Load {
                                path: PathBuf::from(text(&value["path"])),
                                game_audio: value["game_audio"].as_str().map(PathBuf::from),
                                video: value["video"] == true,
                            }));
                    }
                    _ => {}
                },
            }
        }
    }
    fn select(&mut self, client: &AppClient, row: Value) {
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected["directory"] == row["directory"])
        {
            self.selected = Some(row);
            return;
        }
        self.rename = text(&row["name"]).into();
        self.render_gain = row["config"]["gain_db"].as_f64().unwrap_or(-18.);
        let kind = if row["video_path"].as_str().is_some_and(|s| !s.is_empty()) {
            MediaKind::Video
        } else if row["audio_path"].as_str().is_some_and(|s| !s.is_empty()) {
            MediaKind::Processed
        } else {
            MediaKind::Original
        };
        let path = text(&row["directory"]).into();
        self.selected = Some(row);
        self.queue(client, AppCommand::Media { path, kind }, "media");
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        player: &PlaybackSnapshot,
        frame: Option<VideoFrame>,
    ) -> Vec<HostAction> {
        self.show_with_settings(ui, client, player, frame, |_| {})
    }
    pub fn show_with_settings(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        player: &PlaybackSnapshot,
        frame: Option<VideoFrame>,
        mut extra_settings: impl FnMut(&mut egui::Ui),
    ) -> Vec<HostAction> {
        self.poll(client);
        let snapshot = client.snapshot();
        let capture_page = if snapshot.status["video"]["enabled"] == true {
            Page::Video
        } else {
            Page::Audio
        };
        if !self.initialized && snapshot.status["config"].is_object() {
            self.config = snapshot.status["config"].clone();
            self.obs = snapshot.status["obs_link"].clone();
            self.obs["password"] = json!("");
            self.page = capture_page;
            self.initialized = true;
            self.queue(client, AppCommand::Devices, "devices");
            self.queue(client, AppCommand::Recordings, "recordings");
        } else if matches!(self.page, Page::Audio | Page::Video) {
            self.page = capture_page;
        }
        let saving = snapshot.capabilities.saving || snapshot.capabilities.recording;
        if self.prior_saving && !saving {
            self.queue(client, AppCommand::Recordings, "recordings");
        }
        self.prior_saving = saving;
        if self.page == Page::Library && self.library_refresh.elapsed() > Duration::from_secs(2) {
            self.queue(client, AppCommand::Recordings, "recordings");
            self.library_refresh = Instant::now();
        }
        if self.page == Page::Video {
            self.capture.update(ui.ctx(), client.preview_frame());
        } else {
            self.capture.update(ui.ctx(), None);
        }
        let effective_player = if player.source == self.media_source {
            player.clone()
        } else {
            PlaybackSnapshot::default()
        };
        if self.page == Page::Library {
            self.player.update(
                ui.ctx(),
                if player.source == self.media_source {
                    frame
                } else {
                    None
                },
            );
        }
        self.controls.clear();
        self.click_regions.clear();
        self.enabled_controls.clear();
        let old = self.page;
        self.desktop(
            ui,
            client,
            &snapshot,
            &effective_player,
            &mut extra_settings,
        );
        if old == Page::Library && self.page != Page::Library {
            self.actions
                .push(HostAction::Playback(PlaybackCommand::Play(false)));
        }
        if snapshot.capabilities.input_active || player.playing || self.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        std::mem::take(&mut self.actions)
    }
}

pub fn status_label(state: &AppSnapshot) -> &'static str {
    if state.capabilities.saving {
        "保存中"
    } else if state.capabilities.recording {
        "REC"
    } else if state.capabilities.input_active {
        "入力 ON"
    } else {
        "入力 OFF"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_keeps_bgra_colours_and_reuses_texture_until_dimensions_change() {
        let ctx = egui::Context::default();
        let mut preview = VideoTexture::default();
        let frame = VideoFrame {
            width: 2,
            height: 1,
            qpc_ns: 0,
            bgra: Arc::new(vec![0, 0, 255, 255, 255, 0, 0, 255]),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            preview.update(&ctx, Some(frame.clone()))
        });
        let id = preview.texture.as_ref().unwrap().id();
        let delta = &out.textures_delta.set[&id][0];
        assert_eq!(delta.pos, None);
        let egui::ImageData::Color(image) = &delta.image;
        assert_eq!(image.size, [2, 1]);
        assert_eq!(image.pixels, [Color32::RED, Color32::BLUE]);
        out.textures_delta.clear();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            preview.update(&ctx, Some(frame.clone()))
        });
        assert!(
            !out.textures_delta.set.contains_key(&id),
            "An unchanged frame must not be uploaded again"
        );
        out.textures_delta.clear();
        let mut next = frame.clone();
        next.bgra = Arc::new(vec![0, 255, 0, 255, 255, 255, 255, 255]);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            preview.update(&ctx, Some(next.clone()))
        });
        assert_eq!(out.textures_delta.set[&id][0].pos, Some([0, 0]));
        assert_eq!(preview.texture.as_ref().unwrap().id(), id);
        out.textures_delta.clear();
        let mut resized = frame;
        resized.width = 1;
        resized.height = 2;
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            preview.update(&ctx, Some(resized.clone()))
        });
        assert_eq!(out.textures_delta.set[&id][0].pos, None);
        assert_eq!(preview.texture.as_ref().unwrap().size(), [1, 2]);
        out.textures_delta.clear();
    }
    #[test]
    fn mixed_latin_and_japanese_share_a_baseline_at_every_ui_scale() {
        for scale in [1., 1.5, 2.] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            configure(&ctx, JAPANESE_FONT);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    for size in [10.5, 11.5, 14., 22., 38.] {
                        let galley = ui.painter().layout_no_wrap(
                            "ABC iW 0123456789 ygj 日本語 ＡＢＣ１２３".into(),
                            egui::FontId::new(size, family.clone()),
                            design::TEXT,
                        );
                        let glyphs = &galley.rows[0].row.glyphs;
                        let baseline = glyphs[0].pos.y;
                        for glyph in glyphs {
                            assert!(
                                (glyph.pos.y - baseline).abs() < 0.01,
                                "{} has a different baseline at {size}pt / {scale}x ({family:?})",
                                glyph.chr
                            );
                        }
                        if family == egui::FontFamily::Monospace {
                            let advance = glyphs[0].advance_width;
                            for glyph in glyphs
                                .iter()
                                .filter(|glyph| glyph.chr.is_ascii_alphanumeric())
                            {
                                assert!(
                                    (glyph.advance_width - advance).abs() < 0.01,
                                    "{} lost monospace spacing",
                                    glyph.chr
                                );
                            }
                        }
                    }
                }
            });
            output.textures_delta.clear();
        }
    }
    #[test]
    fn japanese_desktop_layout_exposes_visible_capture_controls() {
        let root = std::env::temp_dir().join(format!(
            "vsm-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let core = vsm_app::AppCore::open(vsm_app::AppOptions {
            settings_path: root.join("settings.json"),
            recordings_root: root.join("takes"),
            fixture: Value::Null,
        })
        .unwrap();
        let client = AppClient::start(core).unwrap();
        let ctx = egui::Context::default();
        configure(&ctx, JAPANESE_FONT);
        let mut gui = StudioUi::default();
        eprintln!("Drawing native UI without a window");
        for size in [Vec2::new(1120., 800.), Vec2::new(820., 640.)] {
            let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(bounds),
                    ..Default::default()
                },
                |ui| {
                    gui.show(ui, &client, &PlaybackSnapshot::default(), None);
                },
            );
            assert!(!output.shapes.is_empty());
            output.textures_delta.clear();
            for key in ["input", "record", "monitor", "gain", "page_settings"] {
                assert!(
                    bounds.contains_rect(gui.controls[key]),
                    "{key} outside {size:?}: {:?}",
                    gui.controls[key]
                );
            }
        }
        client.send(AppCommand::Shutdown).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !client.snapshot().closed && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.snapshot().closed);
        std::fs::remove_dir_all(root).unwrap();
    }
}
