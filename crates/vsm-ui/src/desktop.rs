use super::*;
use design::{self as d, ButtonTone, Icon};
use egui::{Align, Align2, FontId, Rect, Sense, Stroke, pos2, vec2};

impl StudioUi {
    pub(super) fn remember(&mut self, ui: &egui::Ui, key: &'static str, response: &egui::Response) {
        self.controls.insert(key, response.rect);
        let visible = response.interact_rect.intersect(ui.clip_rect());
        if response.enabled()
            && response.sense.senses_click()
            && !response.sense.senses_drag()
            && visible.is_positive()
        {
            self.click_regions.push((response.id, visible));
        }
        self.enabled_controls.insert(
            key,
            response.enabled() && ui.clip_rect().contains(response.rect.center()),
        );
    }
    pub(super) fn status_chip(&self, ui: &mut egui::Ui, state: &AppSnapshot) {
        let color = if state.capabilities.recording {
            d::RED
        } else if state.capabilities.saving {
            d::AMBER
        } else if state.capabilities.input_active {
            d::BLUE
        } else {
            d::MUTED
        };
        d::chip(ui, status_label(state), color);
    }
    pub(super) fn error_notice(&mut self, ui: &mut egui::Ui) {
        if self.message.is_empty() {
            return;
        }
        egui::Frame::new()
            .fill(d::RED.gamma_multiply(0.08))
            .corner_radius(9.)
            .inner_margin(12.)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    d::icon(ui, Icon::More, 16., d::RED);
                    ui.add(egui::Label::new(RichText::new(&self.message).color(d::RED)).wrap());
                    if d::button(ui, Icon::Close, "", vec2(28., 28.), ButtonTone::Quiet)
                        .on_hover_text("閉じる")
                        .clicked()
                    {
                        self.message.clear();
                    }
                });
            });
        ui.add_space(12.);
    }
    pub(super) fn desktop(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        player: &PlaybackSnapshot,
        extra_settings: &mut impl FnMut(&mut egui::Ui),
    ) {
        egui::Panel::left("studio-navigation")
            .resizable(false)
            .exact_size(88.)
            .frame(
                egui::Frame::new()
                    .fill(d::SIDEBAR)
                    .stroke(Stroke::new(1., d::LINE))
                    .inner_margin(10.),
            )
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(68., 58.), Sense::hover());
                let center = rect.center();
                for (index, height) in [8., 17., 27., 14., 23., 8.].iter().enumerate() {
                    let x = center.x - 16. + index as f32 * 6.4;
                    ui.painter().rect_filled(
                        Rect::from_center_size(pos2(x, center.y - 3.), vec2(3.7, *height)),
                        2.,
                        d::BLUE,
                    );
                }
                ui.add_space(20.);
                for (page, label, icon, key) in [
                    (Page::Audio, "音のみ", Icon::Mic, "page_audio"),
                    (Page::Video, "録画", Icon::Video, "page_video"),
                    (Page::Library, "ライブラリ", Icon::Library, "page_library"),
                ] {
                    self.nav_item(ui, client, state, page, label, icon, key);
                    ui.add_space(8.);
                }
                ui.add_space((ui.available_height() - 92.).max(12.));
                self.nav_item(
                    ui,
                    client,
                    state,
                    Page::Settings,
                    "設定",
                    Icon::Settings,
                    "page_settings",
                );
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(d::BACKGROUND).inner_margin(24.))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(match self.page {
                            Page::Audio => "音声収録",
                            Page::Video => "動画収録",
                            Page::Library => "ライブラリ",
                            Page::Settings => "設定",
                        })
                        .strong()
                        .size(23.),
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        self.status_chip(ui, state);
                        if matches!(self.page, Page::Library | Page::Settings)
                            && state.capabilities.can_stop
                        {
                            let response = ui
                                .add_enabled_ui(!self.busy(), |ui| {
                                    d::button(ui, Icon::Stop, "", vec2(30., 30.), ButtonTone::Quiet)
                                })
                                .inner
                                .on_hover_text("収録を停止");
                            if response.clicked() {
                                self.queue(client, AppCommand::SetRecording(false), "record");
                            }
                        }
                    });
                });
                ui.add_space(24.);
                self.error_notice(ui);
                match self.page {
                    Page::Audio | Page::Video => {
                        egui::ScrollArea::vertical()
                            .id_salt("capture-scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                self.capture_panel(ui, client, state, self.page == Page::Video)
                            });
                    }
                    Page::Library => self.library(ui, client, state, player),
                    Page::Settings => {
                        ui.horizontal(|ui| {
                            for (index, label, icon, key) in [
                                (0, "入力", Icon::Mic, "settings_input"),
                                (1, "保存", Icon::Folder, "settings_save"),
                                (2, "OBS", Icon::Link, "settings_obs"),
                                (3, "VR", Icon::Headset, "settings_vr"),
                                (4, "診断", Icon::More, "settings_diagnostics"),
                            ] {
                                let response = d::button(
                                    ui,
                                    icon,
                                    label,
                                    vec2(94., 38.),
                                    if self.settings_tab == index {
                                        ButtonTone::Selected
                                    } else {
                                        ButtonTone::Quiet
                                    },
                                );
                                self.remember(ui, key, &response);
                                if response.clicked() {
                                    if index == 0 && self.settings_tab != 0 {
                                        self.queue(client, AppCommand::Devices, "devices");
                                    }
                                    self.settings_tab = index;
                                }
                            }
                        });
                        ui.add_space(18.);
                        egui::ScrollArea::vertical()
                            .id_salt("settings-scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.settings_tab == 3 {
                                    extra_settings(ui);
                                } else {
                                    self.settings(ui, client, state);
                                }
                            });
                    }
                }
            });
    }
    #[allow(clippy::too_many_arguments)]
    fn nav_item(
        &mut self,
        ui: &mut egui::Ui,
        client: &AppClient,
        state: &AppSnapshot,
        page: Page,
        label: &str,
        icon: Icon,
        key: &'static str,
    ) {
        let selected = self.page == page;
        let mode_change = matches!(page, Page::Audio | Page::Video)
            && (page == Page::Video) != (state.status["video"]["enabled"] == true);
        let response = ui
            .add_enabled_ui(
                !mode_change || (state.capabilities.can_change_mode && !self.busy()),
                |ui| {
                    d::button_area(
                        ui,
                        vec2(68., 64.),
                        if selected {
                            ButtonTone::Selected
                        } else {
                            ButtonTone::Quiet
                        },
                        12.,
                    )
                },
            )
            .inner;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                response.enabled(),
                selected,
                label,
            )
        });
        let color = if !response.enabled() {
            d::MUTED.gamma_multiply(0.4)
        } else if selected {
            d::BLUE
        } else if response.hovered() {
            d::TEXT
        } else {
            d::MUTED
        };
        icon.paint(
            ui.painter(),
            Rect::from_center_size(response.rect.center() - vec2(0., 9.), Vec2::splat(22.)),
            color,
        );
        ui.painter().text(
            response.rect.center() + vec2(0., 18.),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.5),
            color,
        );
        self.remember(ui, key, &response);
        if response.clicked() {
            if mode_change {
                self.request_capture_mode(client, page == Page::Video);
            } else {
                if page == Page::Settings && self.page != Page::Settings {
                    self.queue(client, AppCommand::Devices, "devices");
                }
                self.page = page;
            }
        }
    }
}
