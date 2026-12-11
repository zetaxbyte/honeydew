//! Playlist glass: a neutral shaded body with channel-coloured headers and miniatures.

use eframe::egui::{Mesh, Painter, Rect, pos2};

use crate::metrics::Metrics;
use crate::theme::{Rgba, Theme, channel_color};
use crate::ui::UiCtx;

use super::{CORNER, mix, tint_stops};

/// A compact title strip in U, leaving room below it before the miniature starts.
const HEADER_H: f32 = 0.6;

/// The title strip, including the whole box when its track is collapsed.
pub(crate) fn header(b: Rect, m: &Metrics) -> Rect {
    b.with_max_y((b.top() + m.u(HEADER_H)).min(b.bottom()))
}

/// Paints the playlist's glass surface, with channel colour on its title strip and a neutral body.
pub(crate) fn surface(painter: &Painter, cx: &UiCtx, b: Rect, hue: f32) {
    if !b.is_positive() {
        return;
    }
    let radius = cx.m.u(CORNER).min(b.width() / 2.0).min(b.height() / 2.0);
    let alpha = cx
        .theme
        .options
        .playlist_track_background_transparency
        .clamp(0.0, 1.0);
    gradient(
        painter,
        b,
        radius,
        radius,
        &[
            (0.0, Rgba::hex(0x4A4C4E)),
            (0.44, Rgba::hex(0x202224)),
            (0.70, Rgba::hex(0x1B1D1F)),
            (1.0, Rgba::hex(0x555759)),
        ],
        alpha,
    );
    let strip = header(b, cx.m);
    let color = channel_color(hue, cx.theme);
    let tint = |gray| mix(Rgba::hex(gray), color, 0.80);
    gradient(
        painter,
        strip,
        radius,
        if strip.bottom() == b.bottom() {
            radius
        } else {
            0.0
        },
        &[
            (0.0, tint(0x9B9DA0)),
            (0.18, tint(0x737679)),
            (1.0, tint(0x414447)),
        ],
        alpha,
    );
}

/// A pale title and channel-coloured velocity stops, with the theme's note brightness retained.
pub(crate) fn content(theme: &Theme, hue: f32) -> (Rgba, [Rgba; 3]) {
    let brightness = theme.options.playlist_track_note_brightness / 0.65;
    let stops = tint_stops(&theme.colors, channel_color(hue, theme)).map(|color| {
        let scale = |v: f32| (v * brightness).clamp(0.0, 1.0);
        Rgba::rgb(scale(color.r), scale(color.g), scale(color.b))
    });
    (Rgba::hex(0xF0F1F2), stops)
}

/// A rounded vertical gradient made of independent four-vertex strips. Stops and corner samples share their
/// actual y coordinates, so a narrow clip keeps the same shading as a wide one.
fn gradient(
    painter: &Painter,
    rect: Rect,
    top_radius: f32,
    bottom_radius: f32,
    stops: &[(f32, Rgba)],
    alpha: f32,
) {
    if !rect.is_positive() {
        return;
    }
    let mut rows = vec![rect.top(), rect.bottom()];
    rows.extend(stops.iter().map(|&(at, _)| rect.top() + at * rect.height()));
    for i in 0..=4 {
        let angle = i as f32 * std::f32::consts::FRAC_PI_2 / 4.0;
        let inset = 1.0 - angle.cos();
        rows.push(rect.top() + top_radius * inset);
        rows.push(rect.bottom() - bottom_radius * inset);
    }
    rows.sort_by(f32::total_cmp);
    rows.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    let inset = |y: f32| {
        let (radius, distance) = if y < rect.top() + top_radius {
            (top_radius, rect.top() + top_radius - y)
        } else if y > rect.bottom() - bottom_radius {
            (bottom_radius, y - (rect.bottom() - bottom_radius))
        } else {
            return 0.0;
        };
        radius - (radius * radius - distance * distance).max(0.0).sqrt()
    };
    let color = |y: f32| {
        let at = ((y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        let pair = stops
            .windows(2)
            .find(|pair| at <= pair[1].0)
            .unwrap_or(&stops[stops.len() - 2..]);
        let t = ((at - pair[0].0) / (pair[1].0 - pair[0].0)).clamp(0.0, 1.0);
        Rgba {
            a: alpha,
            ..mix(pair[0].1, pair[1].1, t)
        }
        .to_color32()
    };
    let mut mesh = Mesh::default();
    for pair in rows.windows(2) {
        let (top, bottom) = (pair[0], pair[1]);
        let (top_in, bottom_in) = (inset(top), inset(bottom));
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(rect.left() + top_in, top), color(top));
        mesh.colored_vertex(pos2(rect.right() - top_in, top), color(top));
        mesh.colored_vertex(pos2(rect.left() + bottom_in, bottom), color(bottom));
        mesh.colored_vertex(pos2(rect.right() - bottom_in, bottom), color(bottom));
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base + 2, base + 1, base + 3);
    }
    painter.add(mesh);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_glass_leaves_the_playlist_grid_visible_through_its_surface() {
        let theme = crate::theme::builtin_themes()
            .into_iter()
            .find(|theme| theme.name == "Transparent Glass")
            .expect("Transparent Glass is a built-in theme");
        let opacity = theme.options.playlist_track_background_transparency;
        assert!((0.0..0.9).contains(&opacity));

        let m = Metrics::from_pixels_per_point(1.0, crate::metrics::DEFAULT_UI_SCALE);
        let cx = UiCtx {
            theme: &theme,
            m: &m,
        };
        let rect = Rect::from_min_max(
            eframe::egui::pos2(100.0, 100.0),
            eframe::egui::pos2(220.0, 160.0),
        );
        let output =
            eframe::egui::Context::default().run(eframe::egui::RawInput::default(), |ctx| {
                eframe::egui::CentralPanel::default()
                    .frame(eframe::egui::Frame::NONE)
                    .show(ctx, |ui| surface(ui.painter(), &cx, rect, 0.3));
            });
        let meshes: Vec<_> = output
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                eframe::egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 2, "body and header each use a glass gradient");
        let expected_alpha = (opacity * 255.0).round() as u8;
        assert!(meshes.iter().all(|mesh| {
            mesh.vertices
                .iter()
                .all(|vertex| vertex.color.a() == expected_alpha)
        }));
    }
}
