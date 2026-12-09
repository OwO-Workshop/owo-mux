use std::rc::Rc;

use gpui::{Context, ExternalPaths, FontWeight, MouseButton, canvas, div, prelude::*, px, rgb};
use owo_mux_core::{CockpitController, SessionStatus, ThemeColors};

use crate::cockpit_shell::CockpitShell;
use crate::panels::sidebar::HELPER_ACCENT_PURPLE;
use crate::panels::{simple_tooltip_builder, status_color};
use crate::terminal_canvas::{ShapedRowCache, paint_terminal_snapshot};

/// Props for the docked always-on `OwO Helper` Right Panel body (`#515`).
pub(crate) struct HelperPanelProps {
    /// True when keyboard input is currently routed to the docked Helper PTY and the window is focused.
    pub(crate) is_focused: bool,
    /// True while a native AppKit drag is hovering over the docked Helper terminal pane.
    pub(crate) drag_hover_active: bool,
    /// True when no modal/overlay is blocking file drops onto the docked Helper terminal.
    pub(crate) can_accept_drop: bool,
    /// Active terminal background color from user terminal settings.
    pub(crate) terminal_bg: u32,
}

/// Renders the docked always-on `OwO Helper` panel inside the Right Drawer:
/// compact header (`OwO Helper`, `+` fresh session button, `Open Control` button)
/// and the live Helper PTY canvas.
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

        let can_accept_drop = props.can_accept_drop;
        div()
            .id("right-drawer-helper-terminal")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(props.terminal_bg))
            .border_1()
            .border_color(rgb(if props.drag_hover_active {
                colors.border_accent
            } else if props.is_focused {
                HELPER_ACCENT_PURPLE
            } else {
                props.terminal_bg
            }))
            .can_drop(move |dragged, _window, _cx| {
                can_accept_drop
                    && dragged
                        .downcast_ref::<ExternalPaths>()
                        .is_some_and(|paths| !paths.paths().is_empty())
            })
            .drag_over::<ExternalPaths>(move |style, _paths, _window, _cx| {
                style.border_color(rgb(colors.border_accent))
            })
            .on_drop(cx.listener(CockpitShell::handle_helper_file_drop))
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
        let exited_helper = controller
            .sessions()
            .iter()
            .rev()
            .find(|session| session.is_helper && session.pty_exited);
        let status_copy = format_helper_empty_state_copy(exited_helper);
        super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "right-drawer-helper-empty",
                heading: None,
                body: gpui::SharedString::from(status_copy),
                action_id: "helper-panel-launch-button",
                action_label: "Launch Helper",
                action_tooltip: "Launch OwO Helper session",
                action_border_color: Some(HELPER_ACCENT_PURPLE),
            },
            colors,
            |shell, window, cx| {
                let _ = shell.ensure_docked_helper_session(window, cx);
            },
            cx,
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
        .child(body)
}

/// Formats the Helper panel empty-state body copy, including `error_message` when the exited Helper errored.
pub(crate) fn format_helper_empty_state_copy(exited_helper: Option<&owo_mux_core::Session>) -> String {
    match exited_helper {
        Some(session) if session.status == SessionStatus::Error => {
            match session
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
            {
                Some(message) => format!("OwO Helper exited with an error:\n{message}"),
                None => "OwO Helper exited with an error.".to_string(),
            }
        }
        _ => "Start OwO Helper to chat with your configured agent.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::format_helper_empty_state_copy;
    use owo_mux_core::{CockpitController, Host, HostId, SessionStatus};

    #[test]
    fn helper_empty_state_copy_surfaces_error_message_or_fallback() -> Result<(), owo_mux_core::CoreError> {
        assert_eq!(
            format_helper_empty_state_copy(None),
            "Start OwO Helper to chat with your configured agent."
        );

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let id = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
        controller.mark_session_pty_exited(id)?;
        controller.set_session_status(id, SessionStatus::Error)?;
        let session = controller
            .session(id)
            .ok_or(owo_mux_core::CoreError::UnknownSession(id))?;
        assert_eq!(
            format_helper_empty_state_copy(Some(session)),
            "OwO Helper exited with an error."
        );

        controller.set_session_error_message(id, Some("Process exited with code 127".into()))?;
        let errored = controller
            .session(id)
            .ok_or(owo_mux_core::CoreError::UnknownSession(id))?;
        assert_eq!(
            format_helper_empty_state_copy(Some(errored)),
            "OwO Helper exited with an error:\nProcess exited with code 127"
        );
        Ok(())
    }
}
