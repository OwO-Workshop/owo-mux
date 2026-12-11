//! Canonical Figma Page 17.2 (`80:2`) GPU-native vector chrome and action icons
//! painted directly on Metal via GPUI `PathBuilder` (`1.5px` utility tiles, `1.75px` actions).

use std::f32::consts::{FRAC_PI_2, PI};

use gpui::{AnyElement, Bounds, PathBuilder, Pixels, Window, canvas, point, prelude::*, px, rgb};

/// Canonical stroke width in logical pixels for Page 17.2 Row A utility tile icons (`1.5px`).
pub(crate) const UTILITY_ICON_STROKE_PX: f32 = 1.5;
/// Canonical stroke width in logical pixels for Page 17.2 canonical action icons (`1.75px`).
pub(crate) const ACTION_ICON_STROKE_PX: f32 = 1.75;
/// Normalized viewBox side length matching Figma Page 17.2 `24×24` icon components.
const VIEWBOX: f32 = 24.0;
/// Polygonal subdivision count for smooth circular arcs at 12–24px logical icon sizes.
const ARC_SEGMENTS: usize = 16;

/// Maps normalized `24×24` viewBox coordinates `(vx, vy)` into screen-space GPUI `Pixels` within `bounds`.
#[inline]
fn vb_point(bounds: Bounds<Pixels>, vx: f32, vy: f32) -> gpui::Point<Pixels> {
    let x = f32::from(bounds.origin.x) + (vx / VIEWBOX) * f32::from(bounds.size.width);
    let y = f32::from(bounds.origin.y) + (vy / VIEWBOX) * f32::from(bounds.size.height);
    point(px(x), px(y))
}

/// Appends a polygonal open polyline in `24×24` viewBox space onto `builder`.
fn stroke_polyline(builder: &mut PathBuilder, bounds: Bounds<Pixels>, pts: &[(f32, f32)]) {
    let Some((&first, rest)) = pts.split_first() else {
        return;
    };
    builder.move_to(vb_point(bounds, first.0, first.1));
    for &(x, y) in rest {
        builder.line_to(vb_point(bounds, x, y));
    }
}

/// Appends a polygonal circular arc in `24×24` viewBox space onto `builder`.
#[allow(clippy::too_many_arguments)]
fn stroke_arc(
    builder: &mut PathBuilder,
    bounds: Bounds<Pixels>,
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    segments: usize,
) {
    let steps = segments.max(2);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let angle = start_rad + (end_rad - start_rad) * t;
        let pt = vb_point(bounds, cx + radius * angle.cos(), cy + radius * angle.sin());
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
}

/// Paints a single-color vector icon using `gpui::canvas` + `PathBuilder::stroke`.
fn paint_vector_icon(
    color: u32,
    size_px: f32,
    stroke_px: f32,
    draw: impl Fn(&mut PathBuilder, Bounds<Pixels>) + 'static,
) -> AnyElement {
    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window: &mut Window, _cx| {
            let mut builder = PathBuilder::stroke(px(stroke_px));
            draw(&mut builder, bounds);
            if let Ok(path) = builder.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .flex_shrink_0()
    .size(px(size_px))
    .into_any_element()
}

/// Renders the Figma Page 17.2 `Tickets` vector ticket-stub icon (`1.5px` stroke).
pub(crate) fn render_ticket_stub_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, UTILITY_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(b, bounds, &[(3.0, 6.0), (21.0, 6.0)]);
        stroke_polyline(b, bounds, &[(3.0, 18.0), (21.0, 18.0)]);
        stroke_polyline(b, bounds, &[(3.0, 6.0), (3.0, 9.5)]);
        stroke_arc(b, bounds, 3.0, 12.0, 2.5, -FRAC_PI_2, FRAC_PI_2, 8);
        stroke_polyline(b, bounds, &[(3.0, 14.5), (3.0, 18.0)]);
        stroke_polyline(b, bounds, &[(21.0, 6.0), (21.0, 9.5)]);
        stroke_arc(b, bounds, 21.0, 12.0, 2.5, FRAC_PI_2, 3.0 * FRAC_PI_2, 8);
        stroke_polyline(b, bounds, &[(21.0, 14.5), (21.0, 18.0)]);
        stroke_polyline(b, bounds, &[(15.0, 6.5), (15.0, 9.0)]);
        stroke_polyline(b, bounds, &[(15.0, 11.0), (15.0, 13.0)]);
        stroke_polyline(b, bounds, &[(15.0, 15.0), (15.0, 17.5)]);
        stroke_polyline(b, bounds, &[(8.0, 10.5), (12.0, 10.5)]);
        stroke_polyline(b, bounds, &[(8.0, 13.5), (11.0, 13.5)]);
    })
}

/// Renders the Figma Page 17.2 `Artifacts` vector folded-page document icon (`1.5px` stroke).
pub(crate) fn render_document_page_vector_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, UTILITY_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(
            b,
            bounds,
            &[
                (14.5, 3.0),
                (6.0, 3.0),
                (5.0, 4.0),
                (5.0, 20.0),
                (6.0, 21.0),
                (18.0, 21.0),
                (19.0, 20.0),
                (19.0, 8.5),
                (14.5, 3.0),
            ],
        );
        stroke_polyline(b, bounds, &[(14.0, 3.0), (14.0, 8.5), (19.0, 8.5)]);
        stroke_polyline(b, bounds, &[(8.5, 13.0), (15.5, 13.0)]);
        stroke_polyline(b, bounds, &[(8.5, 16.5), (13.0, 16.5)]);
    })
}

/// Renders the Figma Page 17.2 `Dictation` vector microphone icon (`1.5px` stroke).
pub(crate) fn render_microphone_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, UTILITY_ICON_STROKE_PX, |b, bounds| {
        stroke_arc(b, bounds, 12.0, 6.0, 3.0, PI, 2.0 * PI, 10);
        stroke_polyline(b, bounds, &[(15.0, 6.0), (15.0, 11.5)]);
        stroke_arc(b, bounds, 12.0, 11.5, 3.0, 0.0, PI, 10);
        stroke_polyline(b, bounds, &[(9.0, 11.5), (9.0, 6.0)]);
        stroke_polyline(b, bounds, &[(6.0, 10.5), (6.0, 12.0)]);
        stroke_arc(b, bounds, 12.0, 12.0, 6.0, PI, 0.0, 14);
        stroke_polyline(b, bounds, &[(18.0, 12.0), (18.0, 10.5)]);
        stroke_polyline(b, bounds, &[(12.0, 18.0), (12.0, 21.0)]);
        stroke_polyline(b, bounds, &[(8.5, 21.0), (15.5, 21.0)]);
    })
}

/// Renders the Figma Page 17.2 `Helper` vector terminal-prompt (`>_`) + sparkle icon (`1.5px` stroke).
pub(crate) fn render_helper_terminal_sparkle_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, UTILITY_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(
            b,
            bounds,
            &[
                (14.0, 5.0),
                (4.5, 5.0),
                (3.5, 6.0),
                (3.5, 18.0),
                (4.5, 19.0),
                (18.5, 19.0),
                (19.5, 18.0),
                (19.5, 12.0),
            ],
        );
        stroke_polyline(b, bounds, &[(7.0, 9.5), (10.5, 12.5), (7.0, 15.5)]);
        stroke_polyline(b, bounds, &[(12.0, 15.5), (16.0, 15.5)]);
        stroke_polyline(b, bounds, &[(18.5, 2.5), (18.5, 8.5)]);
        stroke_polyline(b, bounds, &[(15.5, 5.5), (21.5, 5.5)]);
    })
}

/// Renders the Figma Page 17.2 canonical `icon/close` (`×`) action icon (`1.75px` stroke).
pub(crate) fn render_close_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, ACTION_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(b, bounds, &[(6.0, 6.0), (18.0, 18.0)]);
        stroke_polyline(b, bounds, &[(18.0, 6.0), (6.0, 18.0)]);
    })
}

/// Renders the Figma Page 17.2 canonical `icon/refresh` (`↻`) action icon (`1.75px` stroke).
pub(crate) fn render_refresh_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, ACTION_ICON_STROKE_PX, |b, bounds| {
        let start = 0.25 * PI;
        let end = 1.85 * PI;
        stroke_arc(b, bounds, 12.0, 12.0, 7.0, start, end, ARC_SEGMENTS);
        let tip_x = 12.0 + 7.0 * end.cos();
        let tip_y = 12.0 + 7.0 * end.sin();
        stroke_polyline(
            b,
            bounds,
            &[
                (tip_x - 4.2, tip_y + 0.6),
                (tip_x, tip_y),
                (tip_x + 0.4, tip_y - 4.2),
            ],
        );
    })
}

/// Renders the Figma Page 17.2 canonical `icon/external-link` (`↗`) pop-out action icon (`1.75px` stroke).
pub(crate) fn render_pop_out_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, ACTION_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(
            b,
            bounds,
            &[
                (11.0, 5.5),
                (5.5, 5.5),
                (5.5, 18.5),
                (18.5, 18.5),
                (18.5, 13.0),
            ],
        );
        stroke_polyline(b, bounds, &[(11.5, 12.5), (18.5, 5.5)]);
        stroke_polyline(b, bounds, &[(13.5, 5.5), (18.5, 5.5), (18.5, 10.5)]);
    })
}

/// Renders the Figma Page 17.2 canonical `icon/link` (Copy URL) action icon (`1.75px` stroke).
pub(crate) fn render_link_icon(color: u32, size_px: f32) -> AnyElement {
    paint_vector_icon(color, size_px, ACTION_ICON_STROKE_PX, |b, bounds| {
        stroke_polyline(
            b,
            bounds,
            &[
                (10.0, 13.5),
                (7.5, 16.0),
                (6.0, 16.0),
                (5.0, 15.0),
                (5.0, 13.5),
                (7.5, 11.0),
                (9.0, 11.0),
            ],
        );
        stroke_polyline(
            b,
            bounds,
            &[
                (14.0, 10.5),
                (16.5, 8.0),
                (18.0, 8.0),
                (19.0, 9.0),
                (19.0, 10.5),
                (16.5, 13.0),
                (15.0, 13.0),
            ],
        );
        stroke_polyline(b, bounds, &[(9.5, 14.5), (14.5, 9.5)]);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_stroke_widths_match_figma_page_17_2() {
        const {
            assert!(UTILITY_ICON_STROKE_PX == 1.5);
            assert!(ACTION_ICON_STROKE_PX == 1.75);
            assert!(VIEWBOX == 24.0);
        }
    }
}
