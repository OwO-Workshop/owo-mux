use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    StatusBarSegment, StatusBarSegmentKind, StatusBarTone, StatusBarView, ThemeColors,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;

/// Fixed height in logical pixels of the condensed Bottom Status Bar (22 px fits single-line telemetry cleanly beneath the terminal column).
pub const STATUS_BAR_HEIGHT_PX: f32 = 22.0;
/// Font size in logical pixels for condensed Bottom Status Bar segment labels and values.
const STATUS_BAR_FONT_SIZE_PX: f32 = 10.5;
/// Line height in logical pixels paired with `STATUS_BAR_FONT_SIZE_PX` inside the 22 px bar.
const STATUS_BAR_LINE_HEIGHT_PX: f32 = 13.0;
/// Compact height in logical pixels of the right-hand Keep Alive / System Monitor pill inside the 22 px bar.
const STATUS_BAR_PILL_HEIGHT_PX: f32 = 16.0;

/// Maps a semantic `StatusBarTone` to its active `ThemeColors` 24-bit RGB hex value.
pub(crate) const fn status_bar_tone_color(tone: StatusBarTone, colors: ThemeColors) -> u32 {
    match tone {
        StatusBarTone::Green => colors.status_running,
        StatusBarTone::Yellow => colors.context_warn,
        StatusBarTone::Red => colors.status_error,
        StatusBarTone::Dim => colors.text_muted,
        StatusBarTone::Neutral => colors.text_secondary,
    }
}

/// Renders one telemetry or plan-quota segment (`prefix`, tone-colored `value`, and optional dim `suffix`).
///
/// Renders `StatusBarSegmentKind::Pace` as a crisp rounded badge using `tokens.json` state colors.
fn render_status_bar_segment(segment: &StatusBarSegment, colors: ThemeColors) -> impl IntoElement {
    let value_color = status_bar_tone_color(segment.tone, colors);
    let is_pace_badge = segment.kind == StatusBarSegmentKind::Pace;
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_0p5()
        .when(is_pace_badge, |el| {
            el.h(px(STATUS_BAR_PILL_HEIGHT_PX))
                .px_1p5()
                .rounded_sm()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
        })
        .when(!segment.prefix.is_empty(), |el| {
            el.child(
                div()
                    .text_color(rgb(colors.text_muted))
                    .child(segment.prefix.clone()),
            )
        })
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(value_color))
                .child(segment.value.clone()),
        )
        .when_some(segment.suffix.as_ref(), |el, suffix| {
            el.child(
                div()
                    .text_color(rgb(colors.text_muted))
                    .child(suffix.clone()),
            )
        })
}

/// Renders the condensed 22 px Bottom Status Bar strictly beneath the center Terminal column.
///
/// Clicking the right-hand Keep Alive pill toggles the `⌘S` System Monitor overlay.
pub(crate) fn render_status_bar(
    view: &StatusBarView,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let mut left_strip = div()
        .id("status-bar-segments")
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap_1();

    for (idx, segment) in view.segments.iter().enumerate() {
        if idx > 0 {
            left_strip = left_strip.child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.text_muted))
                    .child("\u{00b7}"),
            );
        }
        left_strip = left_strip.child(render_status_bar_segment(segment, colors));
    }

    let system_pill = view.system_pill.as_ref().map(|pill| {
        let pill_color = status_bar_tone_color(pill.tone, colors);
        let tooltip = pill.tooltip.clone();
        let label = pill.label.clone();
        div()
            .id("status-bar-system-pill")
            .flex_shrink_0()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1p5()
            .rounded_sm()
            .cursor_pointer()
            .flex()
            .items_center()
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .bg(rgb(colors.bg_surface))
            .hover(|style| {
                style
                    .bg(rgb(colors.bg_surface_hover))
                    .border_color(rgb(colors.border_accent))
            })
            .tooltip(simple_tooltip_builder(tooltip, colors))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(pill_color))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.toggle_system_monitor(window, cx);
                }),
            )
            .child(label)
    });

    div()
        .id("bottom-status-bar")
        .flex_shrink_0()
        .w_full()
        .h(px(STATUS_BAR_HEIGHT_PX))
        .px_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .text_size(px(STATUS_BAR_FONT_SIZE_PX))
        .line_height(px(STATUS_BAR_LINE_HEIGHT_PX))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_1p5()
        .child(left_strip)
        .when_some(system_pill, |el, pill| el.child(pill))
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{StatusBarTone, ThemeColors, ThemePreset};

    use super::{STATUS_BAR_HEIGHT_PX, status_bar_tone_color};

    #[test]
    fn status_bar_height_and_tone_colors_match_contract() {
        assert!((22.0..=24.0).contains(&STATUS_BAR_HEIGHT_PX));
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Green, colors),
            colors.status_running
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Yellow, colors),
            colors.context_warn
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Red, colors),
            colors.status_error
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Dim, colors),
            colors.text_muted
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Neutral, colors),
            colors.text_secondary
        );
    }
}
