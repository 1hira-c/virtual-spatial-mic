use super::*;
use design::{self as d, ButtonTone, Icon};
use egui::{Align, vec2};

impl StudioUi {
    pub(super) fn settings(&mut self, ui: &mut egui::Ui, client: &AppClient, state: &AppSnapshot) {
        let before_config = self.config.clone();
        let before_obs = self.obs.clone();
        match self.settings_tab {
            0 => self.input_settings(ui, client, state),
            1 => self.save_settings(ui, client, state),
            2 => self.obs_settings(ui, client, state),
            _ => d::card(ui, |ui| {
                d::section(ui, Icon::More, "診断");
                ui.monospace(serde_json::to_string_pretty(&state.status).unwrap_or_default());
            }),
        }
        if self
            .save_feedback
            .as_ref()
            .is_some_and(|feedback| match feedback.tag {
                "configure" => self.config != before_config,
                "obs" => self.obs != before_obs,
                _ => false,
            })
        {
            self.save_feedback = None;
        }
    }
    fn input_settings(&mut self, ui: &mut egui::Ui, client: &AppClient, state: &AppSnapshot) {
        d::card(ui, |ui| {
            ui.horizontal(|ui| {
                d::section(ui, Icon::Mic, "入力");
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if !state.capabilities.can_configure {
                        d::icon(ui, Icon::Lock, 17., d::AMBER)
                            .on_hover_text("入力をOFFにすると変更できます");
                        ui.label(RichText::new("入力OFFで変更").size(11.5).color(d::MUTED));
                    }
                    if d::button(ui, Icon::Refresh, "", vec2(30., 30.), ButtonTone::Quiet)
                        .on_hover_text("デバイスを更新")
                        .clicked()
                    {
                        self.queue(client, AppCommand::Devices, "devices");
                    }
                });
            });
            ui.add_enabled_ui(state.capabilities.can_configure && !self.busy(), |ui| {
                let field_width = (ui.available_width() - 140.).min(460.);
                egui::Grid::new("input-grid")
                    .spacing(vec2(28., 22.))
                    .min_col_width(100.)
                    .show(ui, |ui| {
                        ui.label(RichText::new("マイク").color(d::MUTED));
                        ui.horizontal(|ui| {
                            let auto = self.config["input_mode"] == "vrchat";
                            for (mode, label) in
                                [("vrchat", "VRChatと同じ"), ("manual", "手動選択")]
                            {
                                if d::button(
                                    ui,
                                    Icon::Mic,
                                    label,
                                    vec2(if mode == "vrchat" { 152. } else { 118. }, 36.),
                                    if auto == (mode == "vrchat") {
                                        ButtonTone::Selected
                                    } else {
                                        ButtonTone::Quiet
                                    },
                                )
                                .on_hover_text(if mode == "vrchat" {
                                    "VRChatと同じマイクを自動選択"
                                } else {
                                    "入力デバイスを選択"
                                })
                                .clicked()
                                {
                                    self.config["input_mode"] = json!(mode);
                                    if mode == "vrchat" {
                                        self.queue(client, AppCommand::Devices, "devices");
                                    }
                                }
                            }
                        });
                        ui.end_row();
                        if self.config["input_mode"] != "vrchat" {
                            ui.label(RichText::new("デバイス").color(d::MUTED));
                            device_picker(
                                ui,
                                "マイク",
                                &self.devices["inputs"],
                                &mut self.config["endpoint_id"],
                                field_width,
                            );
                            ui.end_row();
                        }
                        ui.label(RichText::new("チャンネル").color(d::MUTED));
                        let channels = input_channel_count(
                            &self.config,
                            &self.devices,
                            state.status["fixture"] == true,
                        );
                        let mut channel = self.config["channel"].as_u64().unwrap_or(0);
                        if let Some(channels) = channels
                            && channel >= channels
                            && ui.is_enabled()
                        {
                            channel = 0;
                            self.config["channel"] = json!(channel);
                        }
                        let response = ui
                            .add_enabled_ui(channels.is_some(), |ui| {
                                egui::ComboBox::from_id_salt("input-channel")
                                    .width(156.)
                                    .selected_text(if channels.is_some() {
                                        format!("ch {}", channel + 1)
                                    } else {
                                        "マイク確認待ち".into()
                                    })
                                    .show_ui(ui, |ui| {
                                        for index in 0..channels.unwrap_or(0) {
                                            let response = ui.selectable_value(
                                                &mut channel,
                                                index,
                                                format!("ch {}", index + 1),
                                            );
                                            if index == 1 {
                                                self.remember(ui, "input_channel_2", &response);
                                            }
                                            if response.changed() {
                                                self.config["channel"] = json!(channel);
                                            }
                                        }
                                    })
                                    .response
                            })
                            .inner
                            .on_disabled_hover_text(
                                "マイクを選択するか、デバイス一覧を更新してください",
                            );
                        self.remember(ui, "input_channel", &response);
                        ui.end_row();
                        ui.label(RichText::new("VRChatミュート連動").color(d::MUTED));
                        let mut value = self.config["follow_vrchat_mute"] != false;
                        ui.horizontal(|ui| {
                            if d::toggle(ui, &mut value, "VRChatミュート連動")
                                .on_hover_text("VRChatのミュート中は原音も無音で記録")
                                .changed()
                            {
                                self.config["follow_vrchat_mute"] = json!(value);
                            }
                            if value {
                                ui.label(
                                    RichText::new("原音も無音で保存").size(11.5).color(d::MUTED),
                                );
                            }
                        });
                        ui.end_row();
                        ui.label(RichText::new("モニター出力").color(d::MUTED));
                        device_picker(
                            ui,
                            "モニター出力",
                            &self.devices["outputs"],
                            &mut self.config["monitor_endpoint"],
                            field_width,
                        );
                        ui.end_row();
                    });
                ui.add_space(20.);
                self.config_save_button(ui, client, state);
            });
        });
    }
    fn save_settings(&mut self, ui: &mut egui::Ui, client: &AppClient, state: &AppSnapshot) {
        d::card(ui, |ui| {
            d::section(ui, Icon::Folder, "保存");
            ui.add_enabled_ui(state.capabilities.can_configure && !self.busy(), |ui| {
                let path_width = (ui.available_width() - 240.).clamp(100., 420.);
                egui::Grid::new("save-grid")
                    .spacing(vec2(28., 22.))
                    .min_col_width(100.)
                    .show(ui, |ui| {
                        ui.label(RichText::new("再処理用の原音").color(d::MUTED));
                        let mut value = self.config["save_raw"] != false;
                        if d::toggle(ui, &mut value, "原音を保存")
                            .on_hover_text("再処理用の原音と位置データを保存")
                            .changed()
                        {
                            self.config["save_raw"] = json!(value);
                        }
                        ui.end_row();
                        ui.label(RichText::new("保存先").color(d::MUTED));
                        ui.horizontal(|ui| {
                            let path = text(&self.config["output_root"]);
                            ui.add_sized(
                                vec2(path_width, d::CONTROL_HEIGHT),
                                egui::Label::new(path).truncate(),
                            )
                            .on_hover_text(path);
                            if d::button(
                                ui,
                                Icon::Folder,
                                "変更",
                                vec2(82., d::CONTROL_HEIGHT),
                                ButtonTone::Normal,
                            )
                            .on_hover_text("保存先を選ぶ")
                            .clicked()
                            {
                                self.actions.push(HostAction::ChooseFolder("recordings"));
                            }
                        });
                        ui.end_row();
                    });
                ui.add_space(20.);
                self.config_save_button(ui, client, state);
            });
        });
    }
    fn config_save_button(&mut self, ui: &mut egui::Ui, client: &AppClient, state: &AppSnapshot) {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if self.save_button(ui, "configure") {
                    self.config["gain_db"] = state.status["config"]["gain_db"].clone();
                    self.queue(
                        client,
                        AppCommand::Configure(self.config.clone()),
                        "configure",
                    );
                }
            })
        });
    }
    fn save_button(&mut self, ui: &mut egui::Ui, tag: &'static str) -> bool {
        let saving = self.pending.iter().any(|task| task.tag == tag);
        let feedback = self.save_feedback.as_ref().filter(|feedback| {
            feedback.tag == tag
                && (!feedback.succeeded || feedback.at.elapsed() < Duration::from_secs(3))
        });
        let saved = feedback.is_some_and(|feedback| feedback.succeeded);
        let failed = feedback.is_some_and(|feedback| !feedback.succeeded);
        let (icon, label, tone) = if saving {
            (Icon::Refresh, "保存中", ButtonTone::Accent)
        } else if saved {
            (Icon::Check, "保存済み", ButtonTone::Accent)
        } else if failed {
            (Icon::Save, "再試行", ButtonTone::Accent)
        } else {
            (Icon::Save, "保存", ButtonTone::Accent)
        };
        let response = ui
            .add_enabled_ui(!saving, |ui| {
                d::button(ui, icon, label, vec2(108., 38.), tone)
            })
            .inner;
        self.remember(
            ui,
            if tag == "obs" {
                "obs_save"
            } else {
                "config_save"
            },
            &response,
        );
        if saved {
            self.remember(
                ui,
                if tag == "obs" {
                    "obs_saved"
                } else {
                    "config_saved"
                },
                &response,
            );
        } else if failed {
            self.remember(
                ui,
                if tag == "obs" {
                    "obs_save_error"
                } else {
                    "config_save_error"
                },
                &response,
            );
        }
        response.clicked()
    }
    fn obs_settings(&mut self, ui: &mut egui::Ui, client: &AppClient, state: &AppSnapshot) {
        d::card(ui, |ui| {
            ui.horizontal(|ui| {
                d::section(ui, Icon::Link, "OBS");
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let connected = state.status["obs_link"]["status"]["state"] == "connected";
                    d::chip(
                        ui,
                        if connected {
                            "接続済み"
                        } else {
                            "未接続"
                        },
                        if connected { d::BLUE } else { d::MUTED },
                    );
                });
            });
            ui.add_enabled_ui(
                !state.capabilities.recording && !state.capabilities.saving && !self.busy(),
                |ui| {
                    let mut port_valid = true;
                    egui::Grid::new("obs-grid")
                        .spacing(vec2(28., 22.))
                        .min_col_width(100.)
                        .show(ui, |ui| {
                            ui.label(RichText::new("録画連動").color(d::MUTED));
                            let mut enabled = self.obs["enabled"] == true;
                            if d::toggle(ui, &mut enabled, "OBS録画連動")
                                .on_hover_text("OBSの録画開始・停止に連動")
                                .changed()
                            {
                                self.obs["enabled"] = json!(enabled);
                            }
                            ui.end_row();
                            ui.label(RichText::new("接続先").color(d::MUTED));
                            edit_value(ui, &mut self.obs["host"], false, "127.0.0.1");
                            ui.end_row();
                            ui.label(RichText::new("ポート").color(d::MUTED));
                            let mut port = self.obs["port"].as_i64().unwrap_or(4455);
                            let input =
                                d::integer_input(ui, "obs-port", &mut port, 1..=65535, 112., "");
                            port_valid = input.valid;
                            self.remember(ui, "obs_port", &input.response);
                            if input.response.changed() {
                                self.save_feedback = None;
                            }
                            if input.committed {
                                self.obs["port"] = json!(port);
                            }
                            ui.end_row();
                            ui.label(RichText::new("パスワード").color(d::MUTED));
                            edit_value(
                                ui,
                                &mut self.obs["password"],
                                true,
                                if state.status["obs_link"]["password_set"] == true {
                                    "保存済み（空欄で保持）"
                                } else {
                                    "未設定"
                                },
                            )
                            .on_hover_text("空欄なら保存済みパスワードを保持");
                            ui.end_row();
                        });
                    ui.add_space(20.);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled_ui(port_valid, |ui| self.save_button(ui, "obs"))
                                .inner
                            {
                                self.queue(
                                    client,
                                    AppCommand::ConfigureObs(self.obs.clone()),
                                    "obs",
                                );
                            }
                        })
                    });
                },
            );
        });
    }
}
fn input_channel_count(config: &Value, devices: &Value, fixture: bool) -> Option<u64> {
    if fixture {
        return Some(2);
    }
    let endpoint = if config["input_mode"] == "vrchat" {
        devices["vrchat_microphone"]["endpoint_id"].as_str()?
    } else {
        config["endpoint_id"].as_str()?
    };
    let device = devices["inputs"].as_array()?.iter().find(|device| {
        device["endpoint_id"].as_str() == Some(endpoint) && device["supported"] != false
    })?;
    device["shared_mix_format"]["channels"]
        .as_u64()
        .filter(|channels| *channels > 0)
        .map(|channels| channels.min(32))
}
fn edit_value(ui: &mut egui::Ui, value: &mut Value, password: bool, hint: &str) -> egui::Response {
    let mut string = text(value).to_string();
    let response = ui.add(
        d::text_input(&mut string)
            .password(password)
            .hint_text(hint)
            .min_size(vec2(320., d::CONTROL_HEIGHT))
            .desired_width(320.),
    );
    if response.changed() {
        *value = json!(string);
    }
    response
}
fn device_picker(ui: &mut egui::Ui, id: &str, devices: &Value, selected: &mut Value, width: f32) {
    let rows = devices.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let name = rows
        .iter()
        .find(|row| row["endpoint_id"] == *selected || row["id"] == *selected)
        .map(|r| text(&r["name"]))
        .unwrap_or(if id == "マイク" {
            "入力デバイスを選択"
        } else {
            "出力先を選択"
        });
    egui::ComboBox::from_id_salt(id)
        .width(width.max(100.))
        .selected_text(name)
        .show_ui(ui, |ui| {
            for row in rows {
                let id = row["endpoint_id"]
                    .as_str()
                    .or_else(|| row["id"].as_str())
                    .unwrap_or("");
                let value = text(selected);
                if ui
                    .add_enabled(
                        row["supported"] != false,
                        egui::Button::new(text(&row["name"])).selected(value == id),
                    )
                    .clicked()
                {
                    *selected = json!(id);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_channels_follow_the_selected_device_without_guessing() {
        let devices = json!({"inputs":[
            {"endpoint_id":"mono","supported":true,"shared_mix_format":{"channels":1}},
            {"endpoint_id":"stereo","supported":true,"shared_mix_format":{"channels":2}},
            {"endpoint_id":"unsupported","supported":false,"shared_mix_format":{"channels":8}}
        ],"vrchat_microphone":{"endpoint_id":"stereo"}});
        let mut config = json!({"input_mode":"manual","endpoint_id":"mono"});
        assert_eq!(input_channel_count(&config, &devices, false), Some(1));
        config["endpoint_id"] = json!("stereo");
        assert_eq!(input_channel_count(&config, &devices, false), Some(2));
        config["endpoint_id"] = json!("unsupported");
        assert_eq!(input_channel_count(&config, &devices, false), None);
        config["endpoint_id"] = json!("mono");
        config["input_mode"] = json!("vrchat");
        assert_eq!(input_channel_count(&config, &devices, false), Some(2));
        let mut unresolved = devices.clone();
        unresolved["vrchat_microphone"] = json!({"error":"not running"});
        assert_eq!(input_channel_count(&config, &unresolved, false), None);
        assert_eq!(input_channel_count(&config, &unresolved, true), Some(2));
    }
}
