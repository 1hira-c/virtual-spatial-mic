use super::*;
use design::{self as d, ButtonTone, Icon};
use egui::{Align, Align2, FontId, Rect, Sense, vec2};

impl StudioUi {
    pub(super) fn library(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        player: &PlaybackSnapshot,
    ) {
        egui::Panel::left("takes-list")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(if ui.available_width() > 820. {
                252.
            } else {
                212.
            })
            .frame(
                egui::Frame::new()
                    .fill(d::SURFACE)
                    .corner_radius(14.)
                    .outer_margin(egui::Margin {
                        right: 14,
                        ..Default::default()
                    })
                    .inner_margin(12.),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{}件", self.rows.len()))
                            .monospace()
                            .size(13.)
                            .color(d::MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if d::button(ui, Icon::Refresh, "", vec2(30., 30.), ButtonTone::Quiet)
                            .on_hover_text("一覧を更新")
                            .clicked()
                        {
                            self.queue(client, AppCommand::Recordings, "recordings");
                        }
                    });
                });
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
                    if d::button(
                        ui,
                        Icon::FolderPlus,
                        "開く",
                        vec2(width, 32.),
                        ButtonTone::Quiet,
                    )
                    .on_hover_text("別の録音フォルダーを開く")
                    .clicked()
                    {
                        self.actions.push(HostAction::ChooseFolder("session"));
                    }
                    if d::button(
                        ui,
                        Icon::Folder,
                        "保存先",
                        vec2(width, 32.),
                        ButtonTone::Quiet,
                    )
                    .on_hover_text("保存先を開く")
                    .clicked()
                    {
                        self.queue(client, AppCommand::Reveal(None), "reveal");
                    }
                });
                ui.add_space(12.);
                let mut selection = None;
                egui::ScrollArea::vertical()
                    .id_salt("takes-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for row in &self.rows {
                            let selected = self
                                .selected
                                .as_ref()
                                .is_some_and(|s| s["directory"] == row["directory"]);
                            let can_select = !self.rename_pending
                                && !self.pending.iter().any(|task| task.tag == "rename");
                            let response = ui
                                .add_enabled_ui(can_select, |ui| {
                                    d::button_area(
                                        ui,
                                        vec2(ui.available_width(), 78.),
                                        if selected {
                                            ButtonTone::Selected
                                        } else {
                                            ButtonTone::Quiet
                                        },
                                        9.,
                                    )
                                })
                                .inner;
                            let name = text(&row["name"]);
                            response.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::Button,
                                    response.enabled(),
                                    selected,
                                    name,
                                )
                            });
                            let rect = response.rect.shrink(12.);
                            let video = !text(&row["video_path"]).is_empty();
                            (if video { Icon::Video } else { Icon::Mic }).paint(
                                ui.painter(),
                                Rect::from_min_size(rect.min + vec2(0., 3.), vec2(18., 18.)),
                                if selected || response.hovered() {
                                    d::BLUE
                                } else {
                                    d::MUTED
                                },
                            );
                            let (title, date) = take_name(name);
                            let painter = ui.painter().with_clip_rect(rect);
                            painter.text(
                                rect.min + vec2(29., 1.),
                                Align2::LEFT_TOP,
                                title,
                                FontId::proportional(14.),
                                d::TEXT,
                            );
                            painter.text(
                                rect.min + vec2(29., 28.),
                                Align2::LEFT_TOP,
                                date.unwrap_or_else(|| if video { "MP4" } else { "WAV" }.into()),
                                FontId::proportional(10.5),
                                if selected { d::BLUE } else { d::MUTED },
                            );
                            if row["raw_saved"] == true {
                                painter.text(
                                    rect.right_bottom(),
                                    Align2::RIGHT_BOTTOM,
                                    "原音あり",
                                    FontId::proportional(9.5),
                                    d::MUTED,
                                );
                            }
                            self.controls.entry("take").or_insert(response.rect);
                            self.enabled_controls.entry("take").or_insert(
                                response.enabled()
                                    && ui.clip_rect().contains(response.rect.center()),
                            );
                            if response.clicked() {
                                selection = Some(row.clone());
                            }
                            response.on_hover_text(name);
                            ui.add_space(5.);
                        }
                    });
                if let Some(row) = selection {
                    self.select(client, row);
                }
            });
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(d::SURFACE)
                    .corner_radius(14.)
                    .inner_margin(20.),
            )
            .show(ui, |ui| {
                if let Some(row) = self.selected.clone() {
                    self.player_panel(ui, client, state, player, row);
                } else {
                    let rect = ui.available_rect_before_wrap();
                    Icon::Library.paint(
                        ui.painter(),
                        Rect::from_center_size(rect.center() - vec2(0., 22.), vec2(52., 52.)),
                        d::LINE,
                    );
                    d::centered_label(
                        ui,
                        rect.translate(vec2(0., 28.)),
                        if self.rows.is_empty() {
                            "収録なし"
                        } else {
                            "未選択"
                        },
                        13.,
                        d::MUTED,
                    );
                }
            });
    }
    fn player_panel(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        player: &PlaybackSnapshot,
        row: Value,
    ) {
        let path = text(&row["directory"]).to_string();
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 80.).max(20.);
            ui.add_sized(
                vec2(width, 32.),
                egui::Label::new(
                    RichText::new(take_name(text(&row["name"])).0)
                        .size(18.)
                        .strong(),
                )
                .truncate(),
            )
            .on_hover_text(text(&row["name"]));
            if d::button(ui, Icon::Folder, "", vec2(30., 30.), ButtonTone::Quiet)
                .on_hover_text("フォルダーを開く")
                .clicked()
            {
                self.queue(client, AppCommand::Reveal(Some(path.clone())), "reveal");
            }
            let menu = d::button(ui, Icon::More, "", vec2(30., 30.), ButtonTone::Quiet)
                .on_hover_text("編集・再処理");
            egui::Popup::menu(&menu)
                .width(280.)
                .show(|ui| self.file_menu(ui, client, state, &row, &path));
        });
        ui.add_space(8.);
        ui.horizontal(|ui| {
            for (kind, label, icon, available) in [
                (
                    MediaKind::Video,
                    "動画",
                    Icon::Video,
                    !text(&row["video_path"]).is_empty(),
                ),
                (
                    MediaKind::Processed,
                    "処理済み音声",
                    Icon::Volume,
                    !text(&row["audio_path"]).is_empty(),
                ),
                (
                    MediaKind::Original,
                    "原音",
                    Icon::Mic,
                    row["raw_saved"] == true,
                ),
            ] {
                let response = ui
                    .add_enabled_ui(available && !self.busy(), |ui| {
                        d::button(
                            ui,
                            icon,
                            label,
                            vec2(
                                if kind == MediaKind::Processed {
                                    132.
                                } else {
                                    86.
                                },
                                32.,
                            ),
                            if self.media_kind == kind {
                                ButtonTone::Selected
                            } else {
                                ButtonTone::Quiet
                            },
                        )
                    })
                    .inner;
                if response.clicked() {
                    self.queue(
                        client,
                        AppCommand::Media {
                            path: path.clone(),
                            kind,
                        },
                        "media",
                    );
                }
            }
        });
        ui.add_space(14.);
        let height = (ui.available_height() - 158.).clamp(145., 350.);
        if self.media_kind == MediaKind::Video {
            self.player.show(ui, height);
        } else {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            ui.painter().rect_filled(rect, 10., d::BACKGROUND);
            let content = rect.shrink2(vec2(28., 20.));
            ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
                let icon_rect =
                    Rect::from_center_size(content.center() - vec2(0., 36.), vec2(46., 46.));
                Icon::Headphones.paint(ui.painter(), icon_rect, d::BLUE);
                let meters = Rect::from_min_size(
                    egui::pos2(content.left(), content.center().y + 25.),
                    vec2(content.width(), 70.),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(meters), |ui| {
                    let width = ui.available_width();
                    d::small_meter(ui, "L", player.peaks[0], width);
                    d::small_meter(ui, "R", player.peaks[1], width);
                });
            });
        }
        ui.add_space(12.);
        ui.horizontal(|ui| {
            let response = ui
                .add_enabled_ui(player.loaded, |ui| {
                    d::button(
                        ui,
                        if player.playing {
                            Icon::Pause
                        } else {
                            Icon::Play
                        },
                        "",
                        vec2(42., 36.),
                        ButtonTone::Accent,
                    )
                })
                .inner
                .on_hover_text(if player.playing {
                    "一時停止"
                } else {
                    "再生"
                });
            self.remember(ui, "play", &response);
            if response.clicked() {
                self.actions
                    .push(HostAction::Playback(PlaybackCommand::Play(!player.playing)));
            }
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    player_time(player.position),
                    player_time(player.duration)
                ))
                .monospace()
                .size(12.)
                .color(d::MUTED),
            );
        });
        ui.spacing_mut().slider_width = ui.available_width();
        let mut position = self.seek.unwrap_or(player.position);
        let seek = ui.add_enabled(
            player.loaded,
            egui::Slider::new(&mut position, 0.0..=player.duration.max(0.01))
                .show_value(false)
                .trailing_fill(true),
        );
        self.remember(ui, "seek", &seek);
        seek.widget_info(|| egui::WidgetInfo::slider(seek.enabled(), position, "再生位置"));
        if seek.changed() {
            self.seek = Some(position);
        }
        if seek.drag_stopped() || seek.changed() && !seek.dragged() {
            self.actions
                .push(HostAction::Playback(PlaybackCommand::Seek(position)));
            self.seek = None;
        }
        ui.add_space(8.);
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            d::icon(ui, Icon::Mic, 15., d::MUTED).on_hover_text("マイク");
            ui.label(RichText::new("マイク").size(12.).color(d::MUTED));
            changed |= d::toggle(ui, &mut self.microphone, "マイク音声")
                .on_hover_text("マイク")
                .changed();
            d::icon(ui, Icon::Headphones, 15., d::MUTED).on_hover_text("VRChat音声");
            ui.label(RichText::new("VRChat音声").size(12.).color(d::MUTED));
            if player.has_game_audio {
                changed |= d::toggle(ui, &mut self.game, "VRChat音声")
                    .on_hover_text("VRChat音声")
                    .changed();
            } else {
                ui.add_sized(
                    vec2(40., ui.spacing().interact_size.y),
                    egui::Label::new(
                        RichText::new(if player.loaded { "なし" } else { "—" })
                            .size(11.5)
                            .color(d::MUTED),
                    ),
                )
                .on_hover_text("この音源にはVRChat音声トラックがありません");
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().slider_width = 88.;
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.volume, 0.0..=1.0)
                            .show_value(false)
                            .trailing_fill(true),
                    )
                    .on_hover_text("再生音量")
                    .changed();
                d::icon(
                    ui,
                    if self.volume > 0. {
                        Icon::Volume
                    } else {
                        Icon::Muted
                    },
                    16.,
                    d::MUTED,
                );
            });
        });
        if changed {
            self.actions
                .push(HostAction::Playback(PlaybackCommand::Mix {
                    microphone: self.microphone,
                    game: self.game,
                    volume: self.volume,
                }));
        }
        if !player.error.is_empty() {
            ui.colored_label(d::RED, &player.error);
        }
        if state.status["render"]["active"] == true {
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(
                        state.status["render"]["progress"].as_f64().unwrap_or(0.) as f32,
                    )
                    .desired_width(ui.available_width() - 40.)
                    .desired_height(7.),
                );
                if d::button(ui, Icon::Close, "", vec2(28., 28.), ButtonTone::Quiet)
                    .on_hover_text("再処理をキャンセル")
                    .clicked()
                {
                    self.queue(client, AppCommand::CancelReprocess, "cancel");
                }
            });
        }
        let error = text(&state.status["render"]["error"]);
        if !error.is_empty() {
            ui.colored_label(d::RED, error);
        }
    }
    fn file_menu(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        row: &Value,
        path: &str,
    ) {
        d::section(ui, Icon::Edit, "名前");
        ui.add_enabled_ui(
            !state.capabilities.saving && state.status["render"]["active"] != true && !self.busy(),
            |ui| {
                ui.add(d::text_input(&mut self.rename).desired_width(ui.available_width()));
                if d::button(
                    ui,
                    Icon::Check,
                    "名前を変更",
                    vec2(ui.available_width(), 34.),
                    ButtonTone::Normal,
                )
                .clicked()
                {
                    self.rename_pending = true;
                    self.media_generation += 1;
                    self.media_source = None;
                    self.player = VideoTexture::default();
                    self.actions.push(HostAction::Rename {
                        path: path.into(),
                        name: self.rename.clone(),
                    });
                    ui.close();
                }
            },
        );
        ui.add_space(12.);
        ui.separator();
        ui.add_space(8.);
        d::section(ui, Icon::Reprocess, "再処理");
        ui.label(RichText::new("出力ゲイン").size(12.).color(d::MUTED));
        ui.add(egui::Slider::new(&mut self.render_gain, -60.0..=0.0).text("dB"));
        let label = match self.source_mode.as_str() {
            "head_offset" => "頭部＋口元オフセット",
            "mouth_probe" => "口元プローブ",
            _ => "自動",
        };
        ui.label(RichText::new("音源位置").size(12.).color(d::MUTED));
        egui::ComboBox::from_id_salt("source-mode")
            .selected_text(label)
            .show_ui(ui, |ui| {
                for (mode, label) in [
                    ("auto", "自動"),
                    ("head_offset", "頭部＋口元オフセット"),
                    ("mouth_probe", "口元プローブ"),
                ] {
                    ui.selectable_value(&mut self.source_mode, mode.into(), label);
                }
            });
        let response = ui
            .add_enabled_ui(
                row["can_reprocess"] == true
                    && state.status["render"]["active"] != true
                    && !self.busy(),
                |ui| {
                    d::button(
                        ui,
                        Icon::Reprocess,
                        "再処理",
                        vec2(ui.available_width(), 34.),
                        ButtonTone::Accent,
                    )
                },
            )
            .inner
            .on_hover_text(text(&row["message"]))
            .on_disabled_hover_text(text(&row["message"]));
        if response.clicked() {
            self.queue(
                client,
                AppCommand::Reprocess {
                    path: path.into(),
                    options: json!({"gain_db":self.render_gain,"source_mode":self.source_mode}),
                },
                "reprocess",
            );
            ui.close();
        }
    }
}
fn take_name(name: &str) -> (String, Option<String>) {
    let bytes = name.as_bytes();
    if bytes.len() == 15
        && bytes[8] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, value)| index == 8 || value.is_ascii_digit())
    {
        (
            format!("{}:{}:{}", &name[9..11], &name[11..13], &name[13..15]),
            Some(format!("{}.{}.{}", &name[..4], &name[4..6], &name[6..8])),
        )
    } else {
        (name.into(), None)
    }
}
fn player_time(seconds: f64) -> String {
    format!(
        "{}.{:.0}",
        d::time(seconds),
        (seconds.max(0.).fract() * 10.).floor()
    )
}
