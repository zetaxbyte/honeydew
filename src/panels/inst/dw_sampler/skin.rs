//! Compact IMG faceplate. Native panel controls retain their gesture, automation and parameter menus.
use eframe::egui::{Align2, Color32, Rect, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use honeydew_audio::dw_sampler::{IMG_ENABLE, IMG_SHORT_LOOP};

use crate::metrics::FontSize;
use crate::panels::{ModuleInstance, PanelState};
use crate::params::module_spec;
use crate::ui::UiCtx;

const BACK: Color32 = Color32::from_rgb(38, 39, 47);
const EDGE: Color32 = Color32::from_rgb(15, 18, 23);
const TEXT: Color32 = Color32::from_rgb(183, 188, 195);
const PINK: Color32 = Color32::from_rgb(207, 47, 132);
const CYAN: Color32 = Color32::from_rgb(68, 193, 209);
const YELLOW: Color32 = Color32::from_rgb(219, 181, 53);

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    ui: &Ui,
    cx: &UiCtx,
    module: &ModuleInstance,
    _: &PanelState,
    controls: &[(u32, Rect)],
    _: Rect,
    _: Color32,
) {
    let Some((_, head)) = controls.iter().find(|(id, _)| *id == 60001) else {
        return;
    };
    let bottom = controls
        .iter()
        .filter(|(id, _)| *id > 60000)
        .map(|(_, r)| r.bottom())
        .fold(head.bottom(), f32::max);
    let right = controls
        .iter()
        .filter(|(id, _)| *id > 60000)
        .map(|(_, r)| r.right())
        .fold(head.right(), f32::max);
    let panel = Rect::from_min_max(head.min, pos2(right, bottom));
    let painter = ui.painter();
    let u = cx.m.u(1.0);
    let enabled = module.params.get(IMG_ENABLE).is_none_or(|&v| v >= 0.5);
    painter.rect_filled(panel, 0.0, BACK);
    painter.line_segment(
        [panel.left_top(), panel.left_bottom()],
        Stroke::new(cx.m.t(), EDGE),
    );
    let tab = Rect::from_center_size(head.center(), vec2(2.10 * u, head.height() - 0.08 * u));
    for i in 0..12 {
        let f = i as f32 / 12.0;
        let r = Rect::from_min_max(
            pos2(tab.left(), tab.top() + tab.height() * f),
            pos2(tab.right(), tab.top() + tab.height() * (f + 1.0 / 12.0)),
        );
        painter.rect_filled(
            r,
            0.0,
            if enabled {
                Color32::from_rgb((153.0 - 61.0 * f) as u8, (207.0 - 64.0 * f) as u8, 22)
            } else {
                Color32::from_gray((92.0 - 24.0 * f) as u8)
            },
        );
    }
    painter.rect_stroke(
        tab,
        0.06 * u,
        Stroke::new(cx.m.t(), EDGE),
        StrokeKind::Inside,
    );
    painter.text(
        tab.center(),
        Align2::CENTER_CENTER,
        if enabled { "IMG ON" } else { "IMG OFF" },
        cx.m.font_id(FontSize::Pt8),
        if enabled {
            Color32::from_rgb(37, 59, 11)
        } else {
            TEXT
        },
    );
    for &(id, rect) in controls.iter().filter(|(id, _)| *id > 60001) {
        if id == 60002 {
            let on = module.params.get(IMG_SHORT_LOOP).is_some_and(|&v| v >= 0.5);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "SHORT LOOP",
                cx.m.font_id(FontSize::Pt8),
                if on { TEXT } else { TEXT.gamma_multiply(0.35) },
            );
            let dot = rect.right_center() - vec2(0.28 * u, 0.0);
            painter.circle_stroke(dot, 0.07 * u, Stroke::new(cx.m.t(), TEXT));
            if on {
                painter.circle_filled(dot, 0.04 * u, CYAN);
            }
            continue;
        }
        let (param, label, small, color) = match id {
            61010 => (38, "smooth", true, Some(PINK)),
            61020 => (39, "C SPEED", false, None),
            61100 => (34, "TIME", false, None),
            61110 => (50, "LEN", false, Some(CYAN)),
            61200 => (35, "F SPEED", false, Some(PINK)),
            61210 => (41, "sharp", true, Some(PINK)),
            62020 => (43, "GAIN SCALE", false, None),
            62200 => (37, "MIX", false, Some(CYAN)),
            62100 => (36, "F SCALE", false, Some(YELLOW)),
            63040 => (46, "FORM SHIFT", false, None),
            63050 => (47, "mix", true, Some(YELLOW)),
            61030 | 62010 | 63010 | 63020 => {
                let (param, label, above) = match id {
                    61030 => (40, "looping", true),
                    62010 => (42, "LEVEL", false),
                    63010 => (44, "FREQ", true),
                    _ => (45, "", false),
                };
                let label_h = if label.is_empty() { 0.0 } else { 0.32 * u };
                let center_y = if above {
                    rect.top() + label_h + (rect.height() - label_h) / 2.0
                } else {
                    rect.top() + (rect.height() - label_h) / 2.0
                };
                let body = Rect::from_center_size(
                    pos2(rect.center().x, center_y),
                    vec2(
                        rect.width() - 0.15 * u,
                        (0.43 * u).min(rect.height() - label_h),
                    ),
                );
                painter.rect_filled(body, 0.06 * u, Color32::from_rgb(12, 18, 25));
                painter.rect_stroke(
                    body,
                    0.06 * u,
                    Stroke::new(cx.m.t(), Color32::from_rgb(73, 78, 88)),
                    StrokeKind::Inside,
                );
                let value = module.params.get(param).copied().unwrap_or_default();
                let spec = module_spec(1).and_then(|s| s.params.get(param));
                let item = spec
                    .map(|s| {
                        s.kind
                            .items()
                            .get(s.kind.item(value))
                            .copied()
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                crate::ui::widgets::truncated(
                    painter,
                    body.shrink2(vec2(0.08 * u, 0.0))
                        .with_max_x(body.right() - 0.28 * u),
                    Align2::LEFT_CENTER,
                    item,
                    cx.m.font_id(FontSize::Pt6),
                    TEXT,
                    0,
                );
                let at = body.right_center() - vec2(0.13 * u, 0.0);
                painter.add(Shape::convex_polygon(
                    vec![
                        at + vec2(-0.06 * u, -0.03 * u),
                        at + vec2(0.06 * u, -0.03 * u),
                        at + vec2(0.0, 0.05 * u),
                    ],
                    TEXT,
                    Stroke::NONE,
                ));
                let at = if above {
                    pos2(rect.center().x, rect.top() + label_h / 2.0)
                } else {
                    pos2(rect.center().x, body.bottom() + 0.18 * u)
                };
                painter.text(
                    at,
                    Align2::CENTER_CENTER,
                    label,
                    cx.m.font_id(FontSize::Pt6),
                    TEXT,
                );
                continue;
            }
            _ => continue,
        };
        let value = module
            .params
            .get(param)
            .copied()
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        let radius = if small { 0.18 * u } else { 0.31 * u }.min(rect.width() * 0.37);
        let center = pos2(rect.center().x, rect.center().y - 0.10 * u);
        painter.circle_filled(center + vec2(0.0, 0.045 * u), radius + 0.10 * u, EDGE);
        painter.circle_stroke(
            center,
            radius + 0.065 * u,
            Stroke::new(0.025 * u, Color32::from_rgb(65, 67, 77)),
        );
        if let Some(color) = color {
            let radius = radius + 0.075 * u;
            let angle = |f: f32| (135.0 + 270.0 * f).to_radians();
            let track = (0..=32)
                .map(|i| {
                    let a = angle(i as f32 / 32.0);
                    center + radius * vec2(a.cos(), a.sin())
                })
                .collect();
            painter.add(Shape::line(
                track,
                Stroke::new(0.045 * u, color.gamma_multiply(0.35)),
            ));
            let points = (0..=32)
                .map(|i| {
                    let a = angle(value * i as f32 / 32.0);
                    center + radius * vec2(a.cos(), a.sin())
                })
                .collect();
            painter.add(Shape::line(points, Stroke::new(0.045 * u, color)));
        }
        let face = if small {
            Color32::from_rgb(65, 66, 75)
        } else {
            Color32::from_rgb(138, 143, 154)
        };
        painter.circle_filled(center, radius, face);
        if !small {
            painter.circle_filled(
                center - vec2(0.0, radius * 0.15),
                radius * 0.85,
                Color32::from_rgb(182, 187, 198),
            );
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(0.025 * u, Color32::from_rgb(75, 78, 88)),
            );
        }
        let angle = (135.0 + 270.0 * value).to_radians();
        let direction = vec2(angle.cos(), angle.sin());
        painter.line_segment(
            [
                center + direction * radius * 0.52,
                center + direction * radius * 0.90,
            ],
            Stroke::new(0.04 * u, if small { color.unwrap_or(TEXT) } else { EDGE }),
        );
        painter.text(
            pos2(rect.center().x, center.y + radius + 0.22 * u),
            Align2::CENTER_CENTER,
            label,
            cx.m.font_id(FontSize::Pt6),
            TEXT,
        );
    }
    if !enabled {
        painter.rect_filled(
            Rect::from_min_max(pos2(panel.left(), head.bottom()), panel.right_bottom()),
            0.0,
            Color32::from_black_alpha(72),
        );
    }
}
