use std::rc::Rc;

use gpui::{Context, FontWeight, MouseButton, canvas, div, prelude::*, px, rgb};
use owo_mux_core::{CockpitController, SessionStatus, ThemeColors};

use crate::cockpit_shell::CockpitShell;
use crate::panels::sidebar::HELPER_ACCENT_PURPLE;
use crate::panels::{simple_tooltip_builder, status_color};
use crate::terminal_canvas::{ShapedRowCache, paint_terminal_snapshot};

/// Quick-action prompt chips rendered above the docked OwO Helper terminal.
/// Each entry pairs `(compact_chip_label, prompt_sent_to_helper_pty)`.
pub(crate) const HELPER_PROMPT_CHIPS: &[(&str, &str)] = &[
    ("Open settings", "Open OwO Control settings"),
    ("Check OwO status", "Check OwO status and running services"),
    (
        "Summarize sessions",
        "Summarize my active OwO Mux sessions",
    ),
    ("Switch theme", "Help me switch my OwO theme"),
];

/// Props for the docked always-on `OwO Helper` Right Panel body (`#515`).
pub(crate) struct HelperPanelProps {
    /// True when keyboard input is currently routed to the docked Helper PTY and the window is focused.
    pub(crate) is_focused: bool,
    /// Active terminal background color from user terminal settings.
    pub(crate) terminal_bg: u32,
}

/// Renders the docked always-on `OwO Helper` panel inside the Right Drawer:
/// compact header (`OwO Helper`, `+` fresh session button, `Open Control` button),
/// clickable prompt chips bar, and the live Helper PTY canvas.
pub(crate) fn render_helper_context_panel(
    controller: &CockpitController,
    props: HelperPanelProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let helper_session = controller
        .helper_session_id()
        .and_then(|id| controller.session(id));
    let helper_status = helper_session.map(|session| session.status);
    let helper_running = helper_session.is_some();

    let header = div()
        .id("right-drawer-helper-header")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_1p5()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(HELPER_ACCENT_PURPLE))
                        .child("\u{2726}"),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("OwO Helper"),
                )
                .when_some(helper_status, |el, status| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(rgb(status_color(status, colors))),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id("helper-panel-new-session")
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_color(rgb(colors.text_secondary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(HELPER_ACCENT_PURPLE))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(
                            "Start a fresh OwO Helper session",
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.restart_helper_session(window, cx);
                            }),
                        )
                        .child("+"),
                )
                .child(
                    div()
                        .id("helper-panel-open-control")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_color(rgb(colors.text_secondary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(
                            "Open OwO Control (`owo ui config`)",
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.open_owo_control_webview(Some(window), cx);
                            }),
                        )
                        .child("Open Control"),
                ),
        );

    let mut chips_bar = div()
        .id("right-drawer-helper-prompt-chips")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .px_2()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1();

    for (idx, &(label, prompt)) in HELPER_PROMPT_CHIPS.iter().enumerate() {
        chips_bar = chips_bar.child(
            div()
                .id(("helper-prompt-chip", idx))
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .text_color(rgb(colors.text_secondary))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(HELPER_ACCENT_PURPLE))
                        .text_color(rgb(colors.text_primary))
                })
                .tooltip(simple_tooltip_builder(prompt, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.send_helper_prompt_chip(prompt, window, cx);
                    }),
                )
                .child(label),
        );
    }

    let body = if helper_running {
        let shell_entity = cx.entity().clone();
        let is_focused = props.is_focused;
        let terminal_surface = canvas(
            move |bounds, window, cx| {
                shell_entity.update(cx, |shell, cx| {
                    let cell_width = shell.cached_or_measure_cell_width(window);
                    let (session_id, snapshot) =
                        shell.resize_and_snapshot_helper(bounds, f32::from(cell_width), cx);
                    let render_config = shell.active_terminal_render_config();
                    let shaped_row_cache = Rc::clone(&shell.shaped_row_cache);
                    (
                        cell_width,
                        session_id,
                        snapshot,
                        render_config,
                        shaped_row_cache,
                    )
                })
            },
            move |bounds,
                  (cell_width, session_id, snapshot, render_config, shaped_row_cache),
                  window,
                  cx| {
                if let Some(snapshot) = snapshot {
                    let mut fallback_cache = ShapedRowCache::new();
                    let mut borrowed_cache = shaped_row_cache.try_borrow_mut().ok();
                    let active_cache = borrowed_cache.as_deref_mut().unwrap_or(&mut fallback_cache);
                    paint_terminal_snapshot(
                        bounds,
                        session_id,
                        &snapshot,
                        colors,
                        &render_config,
                        cell_width,
                        is_focused,
                        None,
                        None,
                        None,
                        active_cache,
                        window,
                        cx,
                    );
                }
            },
        )
        .size_full();

        div()
            .id("right-drawer-helper-terminal")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(props.terminal_bg))
            .border_1()
            .border_color(rgb(if props.is_focused {
                HELPER_ACCENT_PURPLE
            } else {
                props.terminal_bg
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.focus_docked_helper_pane(window, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|shell, event, _window, cx| {
                cx.stop_propagation();
                shell.handle_helper_scroll_wheel(event, cx);
            }))
            .child(terminal_surface)
            .into_any_element()
    } else {
        let status_copy = match helper_status {
            Some(SessionStatus::Error) => "OwO Helper exited with an error.",
            _ => "Start OwO Helper to chat with your configured agent.",
        };
        div()
            .id("right-drawer-helper-empty")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .p_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .child(status_copy),
            )
            .child(
                div()
                    .id("helper-panel-launch-button")
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgb(colors.bg_surface_active))
                    .border_1()
                    .border_color(rgb(HELPER_ACCENT_PURPLE))
                    .text_color(rgb(colors.text_primary))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .tooltip(simple_tooltip_builder("Launch OwO Helper session", colors))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.ensure_docked_helper_session(window, cx);
                        }),
                    )
                    .child("Launch Helper"),
            )
            .into_any_element()
    };

    div()
        .id("right-drawer-helper-panel")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .child(chips_bar)
        .child(body)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::HELPER_PROMPT_CHIPS;

    #[test]
    fn helper_prompt_chips_are_compact_unique_and_non_empty() {
        assert!(!HELPER_PROMPT_CHIPS.is_empty());
        let mut labels = HashSet::new();
        for &(label, prompt) in HELPER_PROMPT_CHIPS {
            assert!(!label.trim().is_empty());
            assert!(!prompt.trim().is_empty());
            assert!(!prompt.contains('\n') && !prompt.contains('\r'));
            assert!(labels.insert(label), "duplicate chip label `{label}`");
        }
    }
}
