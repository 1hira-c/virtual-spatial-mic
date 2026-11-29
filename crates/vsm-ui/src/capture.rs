use super::*;
use design::{self as d, ButtonTone, Icon};
use egui::{Align, Rect, Sense, Stroke, vec2};

const PREVIEW_ASPECT_RATIO: f32 = 16. / 9.;

#[derive(Clone, Copy, Default)]
pub(super) struct Meter {
    peak: f32,
    hold: f32,
    until: Option<Instant>,
}
impl Meter {
    fn update(&mut self, peak: f32, dt: f32) {
        let peak = if peak.is_finite() { peak.max(0.) } else { 0. };
        self.peak = peak.max(self.peak * (-dt * 9.).exp());
        if peak >= self.hold {
            self.hold = peak;
            self.until = Some(Instant::now() + Duration::from_millis(900));
        } else if self.until.is_some_and(|until| Instant::now() > until) {
            self.hold = self.hold.max(peak) * (-dt * 1.8).exp();
        }
    }
}

impl StudioUi {
    pub fn capture_panel(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        video: bool,
    ) {
        self.capture_controls(ui, client, state, video, true);
    }
    pub fn show_overlay(&mut self, ui: &mut egui::Ui, client: &AppClient) {
        self.poll(client);
        let state = client.snapshot();
        if !self.initialized && state.status["config"].is_object() {
            self.config = state.status["config"].clone();
            self.initialized = true;
        }
        let video = state.status["video"]["enabled"] == true;
        self.capture
            .update(ui.ctx(), if video { client.preview_frame() } else { None });
        self.controls.clear();
        self.click_regions.clear();
        self.enabled_controls.clear();
        ui.horizontal(|ui| {
            d::icon(ui, Icon::Mic, 24., d::BLUE);
            ui.label(RichText::new("VSM").strong().size(25.));
            ui.add_space(20.);
            self.overlay_mode_buttons(ui, client, &state, video);
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                self.status_chip(ui, &state);
            });
        });
        ui.add_space(16.);
        self.error_notice(ui);
        self.capture_controls(ui, client, &state, video, false);
    }
    fn overlay_mode_buttons(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        video: bool,
    ) {
        let size = vec2(116., ui.spacing().interact_size.y);
        ui.add_enabled_ui(state.capabilities.can_change_mode && !self.busy(), |ui| {
            for (target_video, key, icon, label) in [
                (false, "mode_audio", Icon::Mic, "録音"),
                (true, "mode_video", Icon::Video, "録画"),
            ] {
                let selected = target_video == video;
                let tone = if selected {
                    ButtonTone::Selected
                } else {
                    ButtonTone::Normal
                };
                let response = d::button(ui, icon, label, size, tone);
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Button,
                        response.enabled(),
                        selected,
                        label,
                    )
                });
                self.remember(ui, key, &response);
                if response.clicked() && !selected {
                    self.request_capture_mode(client, target_video);
                }
            }
        });
    }
    pub(super) fn request_capture_mode(&mut self, client: &AppClient, video: bool) {
        self.queue(
            client,
            AppCommand::SetVideoSetting(VideoSetting::Enabled(video)),
            if video { "mode_video" } else { "mode_audio" },
        );
    }
    fn capture_controls(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        video: bool,
        detailed: bool,
    ) {
        let cap = &state.capabilities;
        let dt = ui.input(|input| input.stable_dt).clamp(0.001, 0.1);
        for (meter, peak) in self.meters.iter_mut().zip(state.peaks) {
            meter.update(peak, dt);
        }
        if cap.recording {
            self.last_take_seconds = state.status["engine"]["recording_seconds"]
                .as_f64()
                .unwrap_or(0.);
        }
        d::card(ui, |ui| {
            self.device_bar(ui, client, state, detailed);
            ui.add_space(16.);
            let screen_height = ui.ctx().input(|input| input.content_rect().height());
            let stage_height = (screen_height - 300.).clamp(245., 390.);
            let side_width = if ui.available_width() > 780. {
                246.
            } else {
                204.
            };
            let stage_width = (ui.available_width() - side_width - 36.).max(180.);
            let stage_alignment = if video { Align::Center } else { Align::Min };
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(stage_width, stage_height),
                    egui::Layout::top_down(stage_alignment),
                    |ui| {
                        ui.set_width(stage_width);
                        if video {
                            let width =
                                stage_width.min((stage_height - 46.) * PREVIEW_ASPECT_RATIO);
                            ui.allocate_ui_with_layout(
                                vec2(width, stage_height),
                                egui::Layout::top_down(Align::Min),
                                |ui| {
                                    self.capture.show(ui, width / PREVIEW_ASPECT_RATIO);
                                    ui.add_space(6.);
                                    ui.horizontal(|ui| {
                                        let meter_width =
                                            (width - 2. * ui.spacing().item_spacing.x) / 3.;
                                        for (label, meter) in
                                            ["入力", "出力 L", "出力 R"].iter().zip(&self.meters)
                                        {
                                            d::small_meter(ui, label, meter.peak, meter_width);
                                        }
                                    });
                                },
                            );
                        } else {
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(stage_width, stage_height),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(rect, 10., d::BACKGROUND);
                            ui.scope_builder(
                                egui::UiBuilder::new().max_rect(rect.shrink2(vec2(16., 4.))),
                                |ui| {
                                    let width = (ui.available_width() - 24.) / 3.;
                                    ui.horizontal(|ui| {
                                        for (label, meter) in
                                            ["入力", "出力 L", "出力 R"].iter().zip(&self.meters)
                                        {
                                            d::meter(
                                                ui,
                                                label,
                                                meter.peak,
                                                meter.hold,
                                                width,
                                                stage_height - 8.,
                                            );
                                        }
                                    });
                                },
                            );
                        }
                    },
                );
                ui.add_space(12.);
                ui.allocate_ui_with_layout(
                    vec2(side_width, stage_height),
                    egui::Layout::top_down(Align::Center),
                    |ui| {
                        ui.set_width(side_width);
                        self.transport(ui, client, state, stage_height);
                    },
                );
            });
        });
        ui.add_space(14.);
        self.connection_strip(ui, client, state, video, detailed);
        if video && detailed {
            ui.add_space(14.);
            d::card(ui, |ui| {
                ui.horizontal(|ui| {
                    d::icon(ui, Icon::Link, 18., d::MUTED);
                    ui.label("Spout連動録画");
                    let mut follow = state.status["video"]["follow_spout_recording"] == true;
                    let response = ui
                        .add_enabled_ui(cap.can_change_mode && !self.busy(), |ui| {
                            d::toggle(ui, &mut follow, "Spout連動録画")
                        })
                        .inner
                        .on_hover_text("SpoutのON / OFFに録画を連動");
                    if response.changed() {
                        self.queue(
                            client,
                            AppCommand::SetVideoSetting(VideoSetting::FollowSpoutRecording(follow)),
                            "video_configure",
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let mut offset = state.status["video"]["audio_offset_ms"]
                            .as_i64()
                            .unwrap_or(0);
                        let input = ui
                            .add_enabled_ui(cap.can_change_mode && !self.busy(), |ui| {
                                d::integer_input(
                                    ui,
                                    "video-audio-offset",
                                    &mut offset,
                                    -2000..=2000,
                                    112.,
                                    "ms",
                                )
                            })
                            .inner;
                        input
                            .response
                            .on_hover_text("動画の音声タイミング：−で早める、＋で遅らせる");
                        if input.committed {
                            self.queue(
                                client,
                                AppCommand::SetVideoSetting(VideoSetting::AudioOffsetMs(offset)),
                                "video_configure",
                            );
                        }
                        d::icon(ui, Icon::Volume, 17., d::MUTED);
                        ui.label(RichText::new("音声同期").size(12.).color(d::MUTED));
                    });
                });
            });
        }
        let error = text(&state.status["video"]["status"]["error"]);
        if !error.is_empty() {
            ui.colored_label(d::RED, error);
        }
    }
    fn device_bar(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        detailed: bool,
    ) {
        let cap = &state.capabilities;
        ui.horizontal(|ui| {
            d::icon(
                ui,
                Icon::Mic,
                19.,
                if cap.input_active { d::BLUE } else { d::MUTED },
            );
            ui.label(RichText::new("マイク").size(12.).color(d::MUTED));
            let device = &state.status["engine"]["input_device"];
            let name = device["name"]
                .as_str()
                .or_else(|| device["description"].as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(if state.status["config"]["input_mode"] == "vrchat" {
                    "自動（VRChat）"
                } else {
                    "手動選択"
                });
            ui.allocate_ui_with_layout(
                vec2((ui.available_width() - 150.).max(40.), 28.),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(RichText::new(name).size(14.).strong()).truncate())
                        .on_hover_text(name);
                },
            );
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let mut enabled = cap.input_active;
                let response = ui
                    .add_enabled_ui(!cap.saving && !self.busy(), |ui| {
                        d::toggle(ui, &mut enabled, "マイク入力")
                    })
                    .inner
                    .on_hover_text("マイク入力のON / OFF");
                self.remember(ui, "input", &response);
                if response.changed() {
                    self.queue(client, AppCommand::SetInput(enabled), "input");
                }
                ui.label(RichText::new("入力").size(12.).color(d::MUTED));
                if detailed {
                    let settings =
                        d::button(ui, Icon::Settings, "", vec2(28., 28.), ButtonTone::Quiet)
                            .on_hover_text("入力設定");
                    if settings.clicked() {
                        self.page = Page::Settings;
                        self.settings_tab = 0;
                    }
                }
            });
        });
    }
    fn transport(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        height: f32,
    ) {
        let cap = &state.capabilities;
        ui.add_space(6.);
        ui.label(
            RichText::new(d::time(self.last_take_seconds))
                .monospace()
                .size(38.)
                .color(if cap.recording { d::TEXT } else { d::MUTED }),
        );
        ui.add_space(10.);
        let response = ui
            .add_enabled_ui((cap.can_start || cap.can_stop) && !self.busy(), |ui| {
                let response = ui
                    .add_sized(vec2(94., 94.), egui::Button::new("").frame(false))
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        if cap.recording {
                            "収録を停止"
                        } else {
                            "収録を開始"
                        },
                    )
                });
                let center = response.rect.center();
                let hovered = response.hovered();
                let down = d::pressed(ui, &response);
                ui.painter().circle_filled(
                    center,
                    46.,
                    d::RED.gamma_multiply(if hovered { 0.24 } else { 0.08 }),
                );
                ui.painter().circle_stroke(
                    center,
                    45.,
                    Stroke::new(
                        if hovered || response.has_focus() {
                            2.
                        } else {
                            1.
                        },
                        d::RED.gamma_multiply(if hovered || response.has_focus() {
                            0.8
                        } else {
                            0.3
                        }),
                    ),
                );
                ui.painter().circle_filled(
                    center,
                    if down {
                        30.
                    } else if hovered {
                        34.
                    } else {
                        32.
                    },
                    d::RED,
                );
                if cap.saving {
                    ui.painter()
                        .circle_stroke(center, 14., Stroke::new(2., d::TEXT));
                } else {
                    (if cap.recording {
                        Icon::Stop
                    } else {
                        Icon::Record
                    })
                    .paint(
                        ui.painter(),
                        Rect::from_center_size(center, vec2(27., 27.)),
                        Color32::WHITE,
                    );
                }
                response
            })
            .inner
            .on_hover_text(if cap.recording {
                "収録を停止"
            } else {
                "収録を開始"
            });
        self.remember(ui, "record", &response);
        if response.clicked() {
            if !cap.recording {
                self.last_take_seconds = 0.;
            }
            self.queue(client, AppCommand::SetRecording(!cap.recording), "record");
        }
        ui.label(
            RichText::new(if cap.saving {
                "保存中"
            } else if cap.recording {
                "停止"
            } else if state.status["video"]["enabled"] == true {
                "録画開始"
            } else {
                "録音開始"
            })
            .size(12.)
            .color(d::MUTED),
        );
        ui.add_space((height - 340.).clamp(4., 50.));
        ui.separator();
        ui.horizontal(|ui| {
            d::icon(ui, Icon::Headphones, 18., d::MUTED);
            ui.label(RichText::new("音声モニター").size(13.));
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let mut monitor = state.status["monitor_enabled"] == true;
                let response = ui
                    .add_enabled_ui(cap.input_active && !self.busy(), |ui| {
                        d::toggle(ui, &mut monitor, "モニター出力")
                    })
                    .inner
                    .on_hover_text("モニター出力のON / OFF");
                self.remember(ui, "monitor", &response);
                if response.changed() {
                    self.queue(
                        client,
                        AppCommand::SetMonitor {
                            enabled: monitor,
                            endpoint: text(&state.status["config"]["monitor_endpoint"]).into(),
                        },
                        "monitor",
                    );
                }
            });
        });
        ui.add_space(6.);
        let mut gain = self
            .gain
            .unwrap_or_else(|| state.status["config"]["gain_db"].as_f64().unwrap_or(-18.));
        ui.horizontal(|ui| {
            ui.label(RichText::new("出力ゲイン").size(10.5).color(d::MUTED));
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{gain:.0} dB")).monospace().size(14.));
                if !cap.can_change_gain {
                    d::icon(ui, Icon::Lock, 13., d::MUTED).on_hover_text("収録・保存中は固定");
                    ui.label(RichText::new("固定").size(10.5).color(d::MUTED));
                }
            });
        });
        ui.spacing_mut().slider_width = ui.available_width();
        let response = ui
            .add_enabled(
                cap.can_change_gain && !self.busy(),
                egui::Slider::new(&mut gain, -60.0..=0.0)
                    .show_value(false)
                    .trailing_fill(true),
            )
            .on_hover_text("出力ゲイン");
        self.remember(ui, "gain", &response);
        response.widget_info(|| egui::WidgetInfo::slider(response.enabled(), gain, "出力ゲイン"));
        if response.changed() {
            self.gain = Some(gain);
        }
        if response.drag_stopped() || response.changed() && !response.dragged() {
            self.queue(client, AppCommand::SetGain(gain), "gain");
        }
    }
    fn connection_strip(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        video: bool,
        detailed: bool,
    ) {
        ui.horizontal(|ui| {
            let active = state.capabilities.input_active;
            d::chip(
                ui,
                if state.status["engine"]["pose_ready"] == true {
                    "位置: 受信中"
                } else if active {
                    "位置: 受信待ち"
                } else {
                    "位置: 未接続"
                },
                if state.status["engine"]["pose_ready"] == true {
                    d::BLUE
                } else if active {
                    d::AMBER
                } else {
                    d::MUTED
                },
            )
            .on_hover_text(text(&state.status["engine"]["message"]));
            let mute = &state.status["engine"]["vrchat_mute"];
            if mute["enabled"] == true {
                let (label, color) = if mute["known"] != true {
                    ("VRChat ミュート不明", d::MUTED)
                } else if mute["muted"] == true {
                    ("VRChat ミュート中", d::RED)
                } else {
                    ("VRChat ミュート解除", d::BLUE)
                };
                d::chip(ui, label, color).on_hover_text("VRChatのマイクミュート状態");
            }
            if video {
                let connection = &state.status["video"]["connection"];
                let connected = connection["state"] == "connected"
                    || state.status["video"]["status"]["active"] == true;
                d::chip(
                    ui,
                    if connected {
                        "映像: 接続済み"
                    } else {
                        "映像: 接続待ち"
                    },
                    if connected { d::BLUE } else { d::AMBER },
                )
                .on_hover_text(text(&connection["hint"]));
                if let (Some(width), Some(height)) =
                    (connection["width"].as_u64(), connection["height"].as_u64())
                {
                    ui.label(
                        RichText::new(format!("{width} × {height}"))
                            .monospace()
                            .size(11.)
                            .color(d::MUTED),
                    );
                }
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if detailed
                    && d::button(
                        ui,
                        Icon::Folder,
                        "保存先",
                        vec2(86., 30.),
                        ButtonTone::Quiet,
                    )
                    .on_hover_text(text(&state.status["config"]["output_root"]))
                    .clicked()
                {
                    self.queue(client, AppCommand::Reveal(None), "reveal");
                }
                ui.label(
                    RichText::new(if state.status["config"]["save_raw"] == true {
                        "原音保存 ON"
                    } else {
                        "原音保存 OFF"
                    })
                    .size(10.5)
                    .color(d::MUTED),
                );
            });
        });
    }
}
