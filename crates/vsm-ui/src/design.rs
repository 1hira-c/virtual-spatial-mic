//! Studio surfaces and vector controls, shared by desktop and VR.
use egui::{
    Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(15, 18, 24);
pub const SIDEBAR: Color32 = Color32::from_rgb(19, 23, 31);
pub const SURFACE: Color32 = Color32::from_rgb(24, 29, 38);
pub const RAISED: Color32 = Color32::from_rgb(33, 40, 52);
pub const HOVERED: Color32 = Color32::from_rgb(46, 59, 78);
pub const LINE: Color32 = Color32::from_rgb(45, 54, 68);
pub const TEXT: Color32 = Color32::from_rgb(233, 239, 248);
pub const MUTED: Color32 = Color32::from_rgb(144, 160, 181);
pub const BLUE: Color32 = Color32::from_rgb(157, 195, 250);
pub const BLUE_BG: Color32 = Color32::from_rgb(31, 58, 96);
pub const BLUE_HOVER: Color32 = Color32::from_rgb(44, 84, 135);
pub const BLUE_PRESSED: Color32 = Color32::from_rgb(22, 45, 76);
pub const GREEN: Color32 = Color32::from_rgb(91, 216, 181);
pub const AMBER: Color32 = Color32::from_rgb(241, 188, 97);
pub const RED: Color32 = Color32::from_rgb(244, 100, 112);
pub const CONTROL_HEIGHT: f32 = 36.;

#[derive(Clone, Copy)]
pub enum Icon {
    Mic,
    Video,
    Library,
    Settings,
    Headphones,
    Folder,
    FolderPlus,
    Refresh,
    Play,
    Pause,
    Stop,
    Record,
    Volume,
    Muted,
    Link,
    Check,
    More,
    Save,
    Edit,
    Reprocess,
    Lock,
    Headset,
    Close,
}
impl Icon {
    fn name(self) -> &'static str {
        match self {
            Self::Mic => "マイク",
            Self::Video => "動画",
            Self::Library => "ライブラリ",
            Self::Settings => "設定",
            Self::Headphones => "モニター",
            Self::Folder => "フォルダー",
            Self::FolderPlus => "フォルダーを開く",
            Self::Refresh => "更新",
            Self::Play => "再生",
            Self::Pause => "一時停止",
            Self::Stop => "停止",
            Self::Record => "録音",
            Self::Volume => "音量",
            Self::Muted => "ミュート",
            Self::Link => "連携",
            Self::Check => "適用",
            Self::More => "メニュー",
            Self::Save => "保存",
            Self::Edit => "名前変更",
            Self::Reprocess => "再処理",
            Self::Lock => "固定",
            Self::Headset => "VR",
            Self::Close => "閉じる",
        }
    }
    pub fn paint(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        let p = |x: f32, y: f32| {
            pos2(
                rect.left() + x * rect.width() / 24.,
                rect.top() + y * rect.height() / 24.,
            )
        };
        let stroke = Stroke::new((rect.width() / 13.).max(1.2), color);
        let line = |a: (f32, f32), b: (f32, f32)| {
            painter.line_segment([p(a.0, a.1), p(b.0, b.1)], stroke);
        };
        let path = |points: &[(f32, f32)]| {
            painter.add(egui::Shape::line(
                points.iter().map(|&(x, y)| p(x, y)).collect(),
                stroke,
            ));
        };
        let outline = |a: (f32, f32), b: (f32, f32), radius| {
            painter.rect_stroke(
                Rect::from_min_max(p(a.0, a.1), p(b.0, b.1)),
                radius,
                stroke,
                StrokeKind::Inside,
            );
        };
        match self {
            Self::Mic => {
                outline((8., 2.), (16., 15.), 5.);
                path(&[
                    (5., 10.),
                    (5., 14.),
                    (7., 18.),
                    (12., 20.),
                    (17., 18.),
                    (19., 14.),
                    (19., 10.),
                ]);
                line((12., 20.), (12., 23.));
            }
            Self::Video => {
                outline((2., 5.), (17., 20.), 3.);
                path(&[(17., 10.), (23., 6.), (23., 19.), (17., 15.)]);
            }
            Self::Library => {
                outline((2., 4.), (7., 21.), 1.);
                outline((10., 4.), (15., 21.), 1.);
                line((18., 5.), (22., 21.));
            }
            Self::Settings => {
                painter.circle_stroke(p(12., 12.), rect.width() * 0.31, stroke);
                painter.circle_stroke(p(12., 12.), rect.width() * 0.12, stroke);
                for i in 0..8 {
                    let a = i as f32 * std::f32::consts::TAU / 8.;
                    let d = vec2(a.cos(), a.sin());
                    painter.line_segment(
                        [
                            p(12., 12.) + d * rect.width() * 0.31,
                            p(12., 12.) + d * rect.width() * 0.45,
                        ],
                        stroke,
                    );
                }
            }
            Self::Headphones => {
                path(&[
                    (3., 14.),
                    (3., 9.),
                    (5., 4.),
                    (9., 2.),
                    (15., 2.),
                    (19., 4.),
                    (21., 9.),
                    (21., 14.),
                ]);
                outline((2., 12.), (7., 21.), 2.);
                outline((17., 12.), (22., 21.), 2.);
            }
            Self::Folder | Self::FolderPlus => {
                path(&[
                    (2., 7.),
                    (2., 4.),
                    (9., 4.),
                    (12., 7.),
                    (22., 7.),
                    (22., 20.),
                    (2., 20.),
                    (2., 7.),
                    (22., 7.),
                ]);
                if matches!(self, Self::FolderPlus) {
                    line((12., 10.), (12., 17.));
                    line((8.5, 13.5), (15.5, 13.5));
                }
            }
            Self::Refresh => {
                path(&[
                    (20., 9.),
                    (17., 4.),
                    (11., 3.),
                    (5., 6.),
                    (3., 12.),
                    (5., 18.),
                    (11., 21.),
                    (17., 19.),
                    (20., 15.),
                ]);
                path(&[(15., 9.), (21., 9.), (21., 3.)]);
            }
            Self::Play => {
                painter.add(egui::Shape::convex_polygon(
                    vec![p(7., 3.), p(21., 12.), p(7., 21.)],
                    color,
                    Stroke::NONE,
                ));
            }
            Self::Pause => {
                for x in [6., 15.] {
                    painter.rect_filled(Rect::from_min_max(p(x, 4.), p(x + 4., 21.)), 1., color);
                }
            }
            Self::Stop => {
                painter.rect_filled(Rect::from_min_max(p(5., 5.), p(19., 19.)), 2., color);
            }
            Self::Record => {
                painter.circle_filled(p(12., 12.), rect.width() * 0.3, color);
            }
            Self::Volume | Self::Muted => {
                path(&[
                    (3., 9.),
                    (7., 9.),
                    (13., 4.),
                    (13., 21.),
                    (7., 16.),
                    (3., 16.),
                    (3., 9.),
                ]);
                if matches!(self, Self::Muted) {
                    line((17., 9.), (23., 16.));
                    line((23., 9.), (17., 16.));
                } else {
                    path(&[(17., 7.), (19., 10.), (19., 15.), (17., 18.)]);
                    path(&[(20., 3.), (23., 8.), (23., 17.), (20., 22.)]);
                }
            }
            Self::Link => {
                outline((2., 8.), (14., 17.), 4.);
                outline((10., 3.), (22., 12.), 4.);
                line((9., 13.), (15., 9.));
            }
            Self::Check => path(&[(4., 12.), (9., 17.), (21., 5.)]),
            Self::More => {
                for x in [4., 12., 20.] {
                    painter.circle_filled(p(x, 12.), rect.width() * 0.07, color);
                }
            }
            Self::Save => {
                path(&[
                    (3., 3.),
                    (17., 3.),
                    (22., 8.),
                    (22., 22.),
                    (3., 22.),
                    (3., 3.),
                ]);
                outline((7., 3.), (16., 10.), 0.);
                outline((7., 15.), (18., 22.), 0.);
            }
            Self::Edit => {
                path(&[
                    (4., 16.),
                    (16., 4.),
                    (21., 9.),
                    (9., 21.),
                    (3., 22.),
                    (4., 16.),
                    (9., 21.),
                ]);
            }
            Self::Reprocess => {
                path(&[(4., 5.), (4., 19.), (20., 19.), (20., 5.), (4., 5.)]);
                line((8., 11.), (16., 11.));
                line((8., 15.), (13., 15.));
                path(&[(17., 1.), (22., 1.), (22., 6.)]);
            }
            Self::Lock => {
                outline((4., 10.), (20., 22.), 3.);
                path(&[
                    (7., 10.),
                    (7., 6.),
                    (9., 3.),
                    (15., 3.),
                    (17., 6.),
                    (17., 10.),
                ]);
                line((12., 15.), (12., 18.));
            }
            Self::Headset => {
                outline((2., 6.), (22., 19.), 5.);
                painter.circle_stroke(p(8., 12.), rect.width() * 0.09, stroke);
                painter.circle_stroke(p(16., 12.), rect.width() * 0.09, stroke);
            }
            Self::Close => {
                line((5., 5.), (19., 19.));
                line((19., 5.), (5., 19.));
            }
        }
    }
}

pub fn icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    icon.paint(ui.painter(), rect.shrink(1.), color);
    response
}

#[derive(Clone, Copy)]
pub enum ButtonTone {
    Normal,
    Accent,
    Selected,
    Quiet,
}
pub fn pressed(ui: &Ui, response: &Response) -> bool {
    response.enabled()
        && (response.is_pointer_button_down_on()
            || response.has_focus()
                && ui.input(|input| {
                    input.key_down(egui::Key::Space) || input.key_down(egui::Key::Enter)
                }))
}

pub fn button_area(ui: &mut Ui, size: Vec2, tone: ButtonTone, radius: f32) -> Response {
    let response = ui
        .add_sized(
            size,
            egui::Button::new("").small().min_size(size).frame(false),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = response.enabled() && response.hovered();
    let down = pressed(ui, &response);
    let (idle, hover, active, edge) = match tone {
        ButtonTone::Normal => (RAISED, HOVERED, BLUE_BG, LINE),
        ButtonTone::Accent | ButtonTone::Selected => {
            (BLUE_BG, BLUE_HOVER, BLUE_PRESSED, BLUE.gamma_multiply(0.3))
        }
        ButtonTone::Quiet => (Color32::TRANSPARENT, RAISED, BLUE_BG, Color32::TRANSPARENT),
    };
    let fill = if down {
        active
    } else if hovered {
        hover
    } else {
        idle
    };
    let focused = response.enabled() && response.has_focus();
    let stroke = if hovered || down || focused {
        Stroke::new(if focused || down { 1.5 } else { 1. }, BLUE)
    } else {
        Stroke::new(1., edge)
    };
    ui.painter().rect_filled(response.rect, radius, fill);
    ui.painter()
        .rect_stroke(response.rect, radius, stroke, StrokeKind::Inside);
    response
}

pub fn button(ui: &mut Ui, icon: Icon, label: &str, size: Vec2, tone: ButtonTone) -> Response {
    let response = button_area(ui, size, tone, 9.);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            if label.is_empty() { icon.name() } else { label },
        )
    });
    let color = if !response.enabled() {
        MUTED
    } else {
        match tone {
            ButtonTone::Accent | ButtonTone::Selected => BLUE,
            _ => TEXT,
        }
    };
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(label.into(), font, color);
    let icon_size = if label.is_empty() { 20. } else { 17. };
    let width = icon_size
        + if label.is_empty() {
            0.
        } else {
            9. + galley.size().x
        };
    let left = response.rect.center().x - width / 2.;
    let center_y = response.rect.center().y + if pressed(ui, &response) { 1. } else { 0. };
    icon.paint(
        ui.painter(),
        Rect::from_center_size(
            pos2(left + icon_size / 2., center_y),
            Vec2::splat(icon_size),
        ),
        color,
    );
    if !label.is_empty() {
        ui.painter().galley(
            pos2(left + icon_size + 9., center_y - galley.size().y / 2.),
            galley,
            color,
        );
    }
    response
}

pub fn toggle(ui: &mut Ui, value: &mut bool, label: &str) -> Response {
    let mut response = ui
        .add(
            egui::Button::new("")
                .frame(false)
                .min_size(vec2(40., ui.spacing().interact_size.y)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, label)
    });
    let t = ui.ctx().animate_bool(response.id, *value);
    let rect = Rect::from_center_size(response.rect.center(), vec2(36., 20.));
    let highlighted = response.enabled() && (response.hovered() || response.has_focus());
    let down = pressed(ui, &response);
    if highlighted {
        ui.painter().rect_filled(rect.expand(3.), 13., BLUE_BG);
        ui.painter().rect_stroke(
            rect.expand(3.),
            13.,
            Stroke::new(1., BLUE),
            StrokeKind::Inside,
        );
    }
    ui.painter().rect_filled(
        rect,
        10.,
        if *value {
            if highlighted { BLUE_HOVER } else { BLUE_BG }
        } else if highlighted {
            HOVERED
        } else {
            LINE
        },
    );
    ui.painter().circle_filled(
        pos2(rect.left() + 10. + t * 16., rect.center().y),
        if down { 6. } else { 7. },
        if *value {
            BLUE
        } else if highlighted {
            TEXT
        } else {
            MUTED
        },
    );
    response
}

pub fn text_input(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text)
        .min_size(vec2(0., CONTROL_HEIGHT))
        .margin(egui::Margin::symmetric(12, 8))
        .vertical_align(egui::Align::Center)
}

#[derive(Clone)]
struct IntegerEdit {
    text: String,
    source: i64,
}
pub struct IntegerInput {
    pub response: Response,
    pub valid: bool,
    pub committed: bool,
}
pub fn integer_input(
    ui: &mut Ui,
    id: &str,
    value: &mut i64,
    range: std::ops::RangeInclusive<i64>,
    width: f32,
    unit: &str,
) -> IntegerInput {
    let id = ui.make_persistent_id(id);
    let mut edit = ui
        .data_mut(|data| data.get_temp::<IntegerEdit>(id))
        .unwrap_or_else(|| IntegerEdit {
            text: value.to_string(),
            source: *value,
        });
    if edit.source != *value
        || ui.memory(|memory| memory.has_focus(id))
            && ui.input(|input| input.key_pressed(egui::Key::Escape))
    {
        edit.text = value.to_string();
        edit.source = *value;
    }
    let mut committed = false;
    let mut valid = false;
    let response = ui
        .horizontal(|ui| {
            let response = ui.add(
                text_input(&mut edit.text)
                    .id(id)
                    .min_size(vec2(width, CONTROL_HEIGHT))
                    .desired_width(width)
                    .char_limit(8)
                    .suffix(egui::RichText::new(unit.to_owned()).color(MUTED)),
            );
            let parsed = edit
                .text
                .parse::<i64>()
                .ok()
                .filter(|number| range.contains(number));
            valid = parsed.is_some();
            if let Some(number) = parsed {
                if response.lost_focus()
                    || response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
                {
                    committed = *value != number;
                    *value = number;
                    edit.source = number;
                }
            } else {
                ui.painter().rect_stroke(
                    response.rect,
                    7.,
                    Stroke::new(1., RED),
                    StrokeKind::Inside,
                );
                ui.label(
                    egui::RichText::new(format!("{}〜{}", range.start(), range.end()))
                        .size(11.5)
                        .color(RED),
                );
            }
            response
        })
        .inner;
    ui.data_mut(|data| data.insert_temp(id, edit));
    IntegerInput {
        response,
        valid,
        committed,
    }
}

pub fn chip(ui: &mut Ui, label: &str, color: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(11.5), color);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 30., 26.), Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), label));
    ui.painter()
        .rect_filled(rect, 13., color.gamma_multiply(0.09));
    ui.painter().rect_stroke(
        rect,
        13.,
        Stroke::new(1., color.gamma_multiply(0.2)),
        StrokeKind::Inside,
    );
    ui.painter()
        .circle_filled(pos2(rect.left() + 11., rect.center().y), 3., color);
    ui.painter().galley(
        pos2(rect.left() + 20., rect.center().y - galley.size().y / 2.),
        galley,
        color,
    );
    response
}

pub fn card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1., LINE))
        .corner_radius(14.)
        .inner_margin(20.)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

pub fn section(ui: &mut Ui, icon_kind: Icon, title: &str) {
    ui.horizontal(|ui| {
        icon(ui, icon_kind, 18., BLUE);
        ui.label(egui::RichText::new(title).size(15.).strong());
    });
    ui.add_space(8.);
}

pub fn time(seconds: f64) -> String {
    let seconds = if seconds.is_finite() {
        seconds.max(0.).floor() as u64
    } else {
        0
    };
    if seconds >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

pub fn centered_label(ui: &Ui, rect: Rect, text: &str, size: f32, color: Color32) {
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(size),
        color,
    );
}

pub(crate) fn meter(ui: &mut Ui, label: &str, peak: f32, hold: f32, width: f32, height: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter();
    painter.text(
        pos2(rect.center().x, rect.top() + 8.),
        Align2::CENTER_TOP,
        label,
        FontId::proportional(12.),
        MUTED,
    );
    let bar = Rect::from_min_max(
        pos2(rect.center().x - 17., rect.top() + 35.),
        pos2(rect.center().x + 17., rect.bottom() - 42.),
    );
    painter.rect_filled(bar.expand(5.), 8., BACKGROUND);
    let db = |amplitude: f32| {
        if amplitude > 0.000001 {
            (20. * amplitude.log10()).clamp(-60., 0.)
        } else {
            -60.
        }
    };
    let current = db(peak);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::ProgressIndicator,
            ui.is_enabled(),
            format!("{label} {current:.1} dBFS"),
        )
    });
    let segments = 40;
    let step = bar.height() / segments as f32;
    for index in 0..segments {
        let threshold = -60. + 60. * (index + 1) as f32 / segments as f32;
        let color = if threshold > -3. {
            RED
        } else if threshold > -12. {
            AMBER
        } else {
            GREEN
        };
        let segment = Rect::from_min_max(
            pos2(bar.left(), bar.bottom() - (index + 1) as f32 * step),
            pos2(bar.right(), bar.bottom() - index as f32 * step - 2.),
        );
        painter.rect_filled(
            segment,
            1.,
            if current >= threshold {
                color
            } else {
                color.gamma_multiply(0.09)
            },
        );
    }
    for tick in [0., -12., -24., -36., -48., -60.] {
        let y = bar.bottom() - (tick + 60.) / 60. * bar.height();
        painter.line_segment(
            [pos2(bar.right() + 6., y), pos2(bar.right() + 11., y)],
            Stroke::new(1., LINE),
        );
        painter.text(
            pos2(bar.right() + 16., y),
            Align2::LEFT_CENTER,
            format!("{tick:.0}"),
            FontId::monospace(10.),
            MUTED.gamma_multiply(0.75),
        );
    }
    if hold > 0.000001 {
        let y = bar.bottom() - (db(hold) + 60.) / 60. * bar.height();
        painter.line_segment(
            [pos2(bar.left(), y), pos2(bar.right(), y)],
            Stroke::new(2., if hold >= 1. { RED } else { TEXT }),
        );
    }
    painter.text(
        pos2(rect.center().x, rect.bottom() - 10.),
        Align2::CENTER_BOTTOM,
        if peak > 0.000001 {
            format!("{current:.1}")
        } else {
            "−∞".into()
        },
        FontId::monospace(18.),
        if peak >= 1. { RED } else { TEXT },
    );
    painter.text(
        pos2(rect.center().x, rect.bottom()),
        Align2::CENTER_BOTTOM,
        "dBFS",
        FontId::monospace(9.),
        MUTED,
    );
    response.on_hover_text(format!("{label} · dBFS"));
}

pub(crate) fn small_meter(ui: &mut Ui, label: &str, peak: f32, width: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 31.), Sense::hover());
    let painter = ui.painter();
    painter.text(
        rect.left_top(),
        Align2::LEFT_TOP,
        label,
        FontId::proportional(10.5),
        MUTED,
    );
    let db = if peak > 0.000001 {
        (20. * peak.log10()).max(-60.)
    } else {
        -60.
    };
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::ProgressIndicator,
            ui.is_enabled(),
            format!("{label} {db:.1} dBFS"),
        )
    });
    painter.text(
        rect.right_top(),
        Align2::RIGHT_TOP,
        if peak > 0.000001 {
            format!("{db:.1} dBFS")
        } else {
            "−∞ dBFS".into()
        },
        FontId::monospace(10.5),
        MUTED,
    );
    let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 7.), rect.right_bottom());
    painter.rect_filled(bar, 3., BACKGROUND);
    let fill = Rect::from_min_size(
        bar.min,
        vec2(bar.width() * ((db + 60.) / 60.).clamp(0., 1.), bar.height()),
    );
    if fill.width() > 0. {
        painter.rect_filled(fill, 3., if peak >= 1. { RED } else { GREEN });
    }
    response.on_hover_text(format!("{label} · dBFS"));
}
