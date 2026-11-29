use super::*;
use egui::{Align, RichText, vec2};
use vsm_ui::design::{self as d, ButtonTone, Icon};

impl Overlay {
    pub fn settings_ui(&mut self, ui: &mut egui::Ui) {
        d::card(ui, |ui| {
            let mut settings = self.settings();
            let before = settings.clone();
            let status = self.status();
            ui.horizontal(|ui| {
                d::section(ui, Icon::Headset, "VRパネル");
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    d::toggle(ui, &mut settings.enabled, "VRオーバーレイ")
                        .on_hover_text("VRオーバーレイのON / OFF");
                    ui.label(RichText::new("有効").size(12.).color(d::MUTED));
                });
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("接続先").size(12.).color(d::MUTED));
                for runtime in [Runtime::SteamVr, Runtime::Monado] {
                    #[cfg(not(target_os = "linux"))]
                    if runtime == Runtime::Monado {
                        continue;
                    }
                    let label = if runtime == Runtime::SteamVr {
                        "SteamVR"
                    } else {
                        "Monado"
                    };
                    if d::button(
                        ui,
                        Icon::Headset,
                        label,
                        vec2(150., 44.),
                        if settings.runtime == runtime {
                            ButtonTone::Selected
                        } else {
                            ButtonTone::Normal
                        },
                    )
                    .clicked()
                    {
                        settings.runtime = runtime;
                    }
                }
            });
            ui.label(
                RichText::new("起動済みのランタイムに接続")
                    .size(11.5)
                    .color(d::MUTED),
            );
            if settings.runtime == Runtime::Monado {
                ui.add_space(20.);
                egui::Grid::new("vr-summon-grid")
                    .min_col_width(100.)
                    .spacing(vec2(28., 18.))
                    .show(ui, |ui| {
                        ui.label(RichText::new("表示切替ボタン").color(d::MUTED));
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("vr-hand")
                                .selected_text(if settings.hand == Hand::Left {
                                    "左手"
                                } else {
                                    "右手"
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut settings.hand, Hand::Left, "左手");
                                    ui.selectable_value(&mut settings.hand, Hand::Right, "右手");
                                });
                            let label = match settings.button {
                                SummonButton::SecondaryOrMenu => "セカンダリ",
                                SummonButton::Menu => "メニュー",
                                SummonButton::Primary => "プライマリ",
                            };
                            egui::ComboBox::from_id_salt("vr-button")
                                .selected_text(label)
                                .show_ui(ui, |ui| {
                                    for (button, label) in [
                                        (SummonButton::SecondaryOrMenu, "セカンダリ／メニュー"),
                                        (SummonButton::Menu, "左メニュー"),
                                        (SummonButton::Primary, "プライマリ"),
                                    ] {
                                        ui.selectable_value(&mut settings.button, button, label);
                                    }
                                })
                                .response
                                .on_hover_text(
                                    "Frame: View / Menu、Touch: Y / B、Index: B、Vive: メニュー",
                                );
                        });
                        ui.end_row();
                        ui.label(RichText::new("2回押しの間隔").color(d::MUTED));
                        let mut interval = settings.double_tap_ms as i64;
                        let input = d::integer_input(
                            ui,
                            "vr-double-tap-ms",
                            &mut interval,
                            150..=800,
                            112.,
                            "ms",
                        );
                        if input.committed {
                            settings.double_tap_ms = interval as u32;
                        }
                        input.response.on_hover_text("呼び出しボタンを2回押す間隔");
                        ui.end_row();
                    });
                let example = match settings.button {
                    SummonButton::SecondaryOrMenu => {
                        if settings.hand == Hand::Left {
                            "Frame: View / Touch: Y / Index: B / Vive: メニュー"
                        } else {
                            "Frame: Menu / Touch: B / Index: B / Vive: メニュー"
                        }
                    }
                    SummonButton::Menu => "Frame: View / 左手のメニュー（対応機種のみ）",
                    SummonButton::Primary => {
                        if settings.hand == Hand::Left {
                            "Frame: 十字キー上 / Touch: X / Index: A / Vive: パッド押込"
                        } else {
                            "Frame: A / Touch: A / Index: A / Vive: パッド押込"
                        }
                    }
                };
                ui.label(RichText::new(example).size(11.5).color(d::MUTED));
            }
            if settings != before
                && let Err(error) = self.configure(settings.clone())
            {
                self.settings_error = error.to_string();
            }
            ui.add_space(24.);
            ui.horizontal(|ui| {
                let (label, color) = if !settings.enabled {
                    ("無効", d::MUTED)
                } else if status.connected {
                    ("接続済み", d::BLUE)
                } else {
                    ("接続待ち", d::AMBER)
                };
                d::chip(ui, label, color)
                    .on_hover_text(format!("{}\n{}", status.message, status.gpu));
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let response = ui
                        .add_enabled_ui(settings.enabled && status.connected, |ui| {
                            d::button(
                                ui,
                                Icon::Headset,
                                if settings.runtime == Runtime::SteamVr {
                                    "ダッシュボードを開く"
                                } else {
                                    "正面に表示"
                                },
                                vec2(
                                    if settings.runtime == Runtime::SteamVr {
                                        196.
                                    } else {
                                        138.
                                    },
                                    38.,
                                ),
                                ButtonTone::Accent,
                            )
                        })
                        .inner
                        .on_hover_text(if settings.runtime == Runtime::SteamVr {
                            "SteamVRダッシュボードを開く"
                        } else {
                            "正面にパネルを表示"
                        });
                    if response.clicked() {
                        self.show();
                    }
                });
            });
            if settings.enabled && !status.connected && !status.message.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(status.message.trim_start_matches("接続待ち："))
                            .size(12.)
                            .color(d::AMBER),
                    )
                    .truncate(),
                )
                .on_hover_text(&status.message);
            }
            if !self.settings_error.is_empty() {
                ui.colored_label(d::RED, &self.settings_error);
            }
        });
    }
}
