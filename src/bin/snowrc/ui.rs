//! SnowDown's visual language, rendered natively with egui and no extra dependencies.
use eframe::egui::{self, Color32};
use std::time::{Duration, Instant};

pub const ACCENT: Color32 = Color32::from_rgb(51, 119, 237);
pub const INK: Color32 = Color32::from_rgb(28, 40, 62);
pub const MUTED: Color32 = Color32::from_rgb(130, 143, 165);
pub const LINE: Color32 = Color32::from_rgb(224, 230, 241);
pub const FIELD_LINE: Color32 = Color32::from_rgb(220, 229, 241);
pub const TINT: Color32 = Color32::from_rgb(234, 242, 255);
pub const BACKGROUND: Color32 = Color32::from_rgb(250, 251, 253);
pub const SIDEBAR: Color32 = Color32::from_rgb(241, 244, 248);
pub const GOOD: Color32 = Color32::from_rgb(51, 137, 106);
pub const ERROR: Color32 = Color32::from_rgb(183, 55, 64);
const SELECTED_TEXT: Color32 = Color32::from_rgb(38, 88, 170);

pub fn modal_frame(margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::WHITE)
        .corner_radius(16)
        .inner_margin(margin)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .shadow(egui::epaint::Shadow {
            offset: [0, 12],
            blur: 36,
            spread: 0,
            color: Color32::from_black_alpha(23),
        })
}

pub fn backdrop(opacity: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(84, 108, 148, (58.0 * opacity) as u8)
}

pub fn segmented<T: Copy + PartialEq, const N: usize>(
    ui: &mut egui::Ui,
    id: &str,
    rect: egui::Rect,
    choices: [(T, &str); N],
    current: T,
) -> Option<T> {
    let mut chosen = None;
    let radius = rect.height() * 0.5;
    let painter = ui.painter();
    painter.rect_filled(rect, radius, SIDEBAR);
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0_f32, LINE),
        egui::StrokeKind::Inside,
    );
    let width = rect.width() / N as f32;
    for (index, (value, label)) in choices.into_iter().enumerate() {
        let hit = egui::Rect::from_min_size(
            rect.min + egui::vec2(index as f32 * width, 0.0),
            egui::vec2(width, rect.height()),
        );
        let response = ui
            .interact(hit, ui.id().with((id, index)), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = value == current;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                ui.is_enabled(),
                selected,
                label,
            )
        });
        let face = hit.shrink(3.0);
        if selected {
            painter.rect_filled(face, radius - 3.0, Color32::WHITE);
            painter.rect_stroke(
                face,
                radius - 3.0,
                egui::Stroke::new(1.0_f32, FIELD_LINE),
                egui::StrokeKind::Inside,
            );
        } else if response.hovered() {
            painter.rect_filled(face, radius - 3.0, TINT);
        }
        if response.has_focus() {
            painter.rect_stroke(
                face,
                radius - 3.0,
                egui::Stroke::new(1.5_f32, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        painter.text(
            face.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            if selected { SELECTED_TEXT } else { INK },
        );
        if response.clicked() && !selected {
            chosen = Some(value);
        }
    }
    chosen
}

pub fn system_reduces_motion() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut enabled: i32 = 1;
    // Read the user's accessibility preference; never change a Windows setting.
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        ) != 0
            && enabled == 0
    }
}

pub fn mix(from: Color32, to: Color32, amount: f32) -> Color32 {
    egui::lerp(egui::Rgba::from(from)..=egui::Rgba::from(to), amount).into()
}

pub(crate) use super::branding::paint as brand;

#[derive(Clone, Copy)]
pub enum Icon {
    Monitor,
    Laptop,
    User,
    Gear,
    Copy,
    Eye,
    Refresh,
    Shield,
    Search,
    Mail,
    Lock,
    Close,
    Minimize,
    Maximize,
    Arrow,
    External,
}

pub fn text(ui: &egui::Ui, pos: egui::Pos2, value: &str, size: f32, color: Color32, bold: bool) {
    let family = if bold {
        egui::FontFamily::Name("snowrc-semibold".into())
    } else {
        egui::FontFamily::Proportional
    };
    ui.painter().text(
        pos,
        egui::Align2::LEFT_TOP,
        value,
        egui::FontId::new(size, family),
        color,
    );
}

pub fn icon(ui: &egui::Ui, rect: egui::Rect, kind: Icon, color: Color32) {
    let p = ui.painter();
    let c = rect.center();
    let scale = rect.width().min(rect.height()) / 24.0;
    let point = |x: f32, y: f32| c + egui::vec2(x, y) * scale;
    let stroke = egui::Stroke::new(1.5 * scale, color);
    let line = |a: (f32, f32), b: (f32, f32)| {
        p.line_segment([point(a.0, a.1), point(b.0, b.1)], stroke);
    };
    match kind {
        Icon::Monitor | Icon::Laptop => {
            p.rect_stroke(
                egui::Rect::from_min_max(point(-10.0, -8.0), point(10.0, 6.0)),
                2.0 * scale,
                stroke,
                egui::StrokeKind::Inside,
            );
            if matches!(kind, Icon::Monitor) {
                line((0.0, 6.0), (0.0, 10.0));
                line((-5.0, 10.0), (5.0, 10.0));
            } else {
                line((-12.0, 9.0), (12.0, 9.0));
            }
        }
        Icon::User => {
            p.circle_stroke(point(0.0, -5.0), 4.5 * scale, stroke);
            p.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [point(-8.0, 10.0), point(0.0, -4.0), point(8.0, 10.0)],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
        Icon::Copy => {
            p.rect_stroke(
                egui::Rect::from_min_max(point(-8.0, -5.0), point(4.0, 9.0)),
                2.0 * scale,
                stroke,
                egui::StrokeKind::Inside,
            );
            line((-3.0, -9.0), (9.0, -9.0));
            line((9.0, -9.0), (9.0, 5.0));
            line((4.0, 5.0), (9.0, 5.0));
        }
        Icon::Close => {
            line((-6.0, -6.0), (6.0, 6.0));
            line((6.0, -6.0), (-6.0, 6.0));
        }
        Icon::Minimize => line((-7.0, 0.0), (7.0, 0.0)),
        Icon::Maximize => {
            p.rect_stroke(
                egui::Rect::from_min_max(point(-6.0, -6.0), point(6.0, 6.0)),
                1.5 * scale,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Arrow => {
            line((-9.0, 0.0), (9.0, 0.0));
            line((3.0, -6.0), (9.0, 0.0));
            line((3.0, 6.0), (9.0, 0.0));
        }
        Icon::Mail => {
            p.rect_stroke(
                egui::Rect::from_min_max(point(-10.0, -7.0), point(10.0, 7.0)),
                2.0 * scale,
                stroke,
                egui::StrokeKind::Inside,
            );
            line((-9.0, -6.0), (0.0, 1.0));
            line((0.0, 1.0), (9.0, -6.0));
        }
        Icon::Lock => {
            p.rect_stroke(
                egui::Rect::from_min_max(point(-7.0, -1.0), point(7.0, 10.0)),
                2.0 * scale,
                stroke,
                egui::StrokeKind::Inside,
            );
            p.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [point(-4.0, -1.0), point(0.0, -16.0), point(4.0, -1.0)],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
        Icon::Eye => {
            for y in [-12.0, 12.0] {
                p.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                    [point(-11.0, 0.0), point(0.0, y), point(11.0, 0.0)],
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                ));
            }
            p.circle_stroke(c, 3.0 * scale, stroke);
        }
        Icon::Search => {
            p.circle_stroke(point(-2.0, -2.0), 6.5 * scale, stroke);
            line((3.0, 3.0), (9.0, 9.0));
        }
        Icon::Shield => {
            let points = [
                (-8.0, -7.0),
                (0.0, -10.0),
                (8.0, -7.0),
                (7.0, 4.0),
                (0.0, 10.0),
                (-7.0, 4.0),
                (-8.0, -7.0),
            ]
            .map(|v| point(v.0, v.1));
            p.add(egui::Shape::line(points.to_vec(), stroke));
            line((-3.0, 0.0), (-0.5, 3.0));
            line((-0.5, 3.0), (4.0, -2.0));
        }
        Icon::Refresh => {
            let points = (0..=24)
                .map(|n| {
                    let a = (n as f32 * 12.0 + 25.0).to_radians();
                    point(a.cos() * 8.0, a.sin() * 8.0)
                })
                .collect();
            p.add(egui::Shape::line(points, stroke));
            line((7.0, -6.0), (7.0, -1.0));
            line((7.0, -1.0), (2.0, -1.0));
        }
        Icon::Gear => {
            p.circle_stroke(c, 6.0 * scale, stroke);
            p.circle_stroke(c, 2.0 * scale, stroke);
            for n in 0..8 {
                let a = n as f32 * std::f32::consts::FRAC_PI_4;
                line(
                    (a.cos() * 6.0, a.sin() * 6.0),
                    (a.cos() * 10.0, a.sin() * 10.0),
                );
            }
        }
        Icon::External => {
            line((-8.0, -3.0), (-8.0, 8.0));
            line((-8.0, 8.0), (3.0, 8.0));
            line((3.0, 8.0), (3.0, 3.0));
            line((-2.0, -8.0), (8.0, -8.0));
            line((8.0, -8.0), (8.0, 2.0));
            line((-1.0, 1.0), (8.0, -8.0));
        }
    }
}

pub fn icon_button(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    rect: egui::Rect,
    kind: Icon,
    hint: &str,
) -> egui::Response {
    let response = ui.interact(rect, ui.id().with(id), egui::Sense::click());
    let hover = interaction(
        ui,
        &response,
        "hover",
        response.hovered() || response.has_focus(),
    );
    ui.painter()
        .rect_filled(rect, 7.0, TINT.gamma_multiply(hover));
    icon(ui, rect.shrink(5.0), kind, mix(MUTED, ACCENT, hover));
    response
        .on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn toggle(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    label: &str,
    rect: egui::Rect,
    value: &mut bool,
) -> egui::Response {
    let mut response = ui.interact(rect.expand(5.0), ui.id().with(id), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let amount = ui.ctx().animate_bool_responsive(response.id, *value);
    ui.painter().rect_filled(
        rect,
        rect.height() * 0.5,
        mix(Color32::from_rgb(214, 222, 234), ACCENT, amount),
    );
    let radius = rect.height() * 0.5 - 2.5;
    let x = egui::lerp(
        (rect.left() + radius + 2.5)..=(rect.right() - radius - 2.5),
        amount,
    );
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius, Color32::WHITE);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            12,
            egui::Stroke::new(1.0_f32, ACCENT),
            egui::StrokeKind::Outside,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, label)
    });
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// egui schedules frames only while a value is changing.
pub fn interaction(ui: &egui::Ui, response: &egui::Response, key: &str, active: bool) -> f32 {
    ui.ctx()
        .animate_bool_responsive(response.id.with(key), active)
}

pub fn entrance(ctx: &egui::Context, started: Instant, reduced: bool) -> f32 {
    if reduced {
        return 1.0;
    }
    let elapsed = started.elapsed().as_secs_f32() / 0.2;
    if elapsed < 1.0 {
        ctx.request_repaint_after(Duration::from_millis(16));
    }
    let t = elapsed.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn setup(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    let mut visuals = egui::Visuals::light();
    visuals.override_text_color = Some(INK);
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = Color32::WHITE;
    visuals.window_corner_radius = 12.into();
    visuals.window_stroke = egui::Stroke::new(1.0_f32, LINE);
    visuals.selection.bg_fill = TINT;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, SELECTED_TEXT);
    visuals.error_fg_color = ERROR;
    visuals.faint_bg_color = SIDEBAR;
    visuals.menu_corner_radius = 10.into();
    visuals.hyperlink_color = SELECTED_TEXT;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        widget.corner_radius = 8.into();
        widget.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    }
    visuals.widgets.noninteractive.fg_stroke.color = INK;
    visuals.widgets.inactive.bg_fill = Color32::WHITE;
    visuals.widgets.inactive.fg_stroke.color = INK;
    visuals.widgets.inactive.weak_bg_fill = SIDEBAR;
    visuals.widgets.hovered.bg_fill = TINT;
    visuals.widgets.hovered.fg_stroke.color = SELECTED_TEXT;
    visuals.widgets.hovered.weak_bg_fill = TINT;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, FIELD_LINE);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(220, 233, 253);
    visuals.widgets.active.bg_fill = TINT;
    visuals.widgets.active.bg_stroke.color = ACCENT;
    visuals.widgets.active.fg_stroke.color = SELECTED_TEXT;
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.animation_time = 0.15;
        style.spacing.item_spacing = egui::vec2(9.0, 8.0);
        style.spacing.button_padding = egui::vec2(13.0, 8.0);
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(18.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_accept_edge_clicks_and_keyboard_activation() {
        let ctx = egui::Context::default();
        setup(&ctx);
        let bounds = egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(246.0, 36.0));
        let frame = |current, focus: Option<usize>, events| {
            let mut choice = None;
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if let Some(index) = focus {
                            ui.memory_mut(|m| {
                                m.request_focus(ui.id().with(("close_behavior", index)))
                            });
                        }
                        choice = segmented(
                            ui,
                            "close_behavior",
                            bounds,
                            [(0, "每次询问"), (1, "后台运行"), (2, "关闭应用")],
                            current,
                        );
                    });
                },
            );
            choice
        };
        let mut current = 0;
        frame(current, None, vec![]);
        for next in [1, 2, 0, 0] {
            let pos = bounds.left_top() + egui::vec2((next + 1) as f32 * 82.0 - 4.0, 18.0);
            for pressed in [true, false] {
                let choice = frame(
                    current,
                    None,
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
                if !pressed {
                    assert_eq!(choice, (current != next).then_some(next));
                }
            }
            current = next;
        }
        for (next, key) in [(1, egui::Key::Enter), (2, egui::Key::Space)] {
            frame(current, Some(next), vec![]);
            let choice = frame(
                current,
                None,
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            assert_eq!(choice, Some(next));
            current = next;
        }
    }
}
