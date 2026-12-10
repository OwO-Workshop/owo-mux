use gpui::{Context, Entity, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{CockpitController, SessionStatus, ThemeColors};

use crate::cockpit_shell::CockpitShell;
use crate::panels::sidebar::HELPER_ACCENT_PURPLE;
use crate::panels::{TerminalPane, simple_tooltip_builder, status_color};

/// Props for the docked always-on `OwO Helper` Right Panel body (`#515`, `#618`).
pub(crate) struct HelperPanelProps {
    /// Unified GPUI terminal pane entity hosting the docked Helper PTY.
    pub(crate) pane: Entity<TerminalPane>,
}

/// Renders the docked always-on `OwO Helper` panel inside the Right Drawer:
/// compact header (`OwO Helper`, `+` fresh session button, `Open Control` button)
/// wrapping the unified `Entity<TerminalPane>`.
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
        props.pane.into_any_element()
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

/// Renders the Brass-coupled Agent Driver right panel paired with an active Unified Browser (`WKWebView`) session (`#675`).
pub(crate) fn render_coupled_driver_panel(
    controller: &CockpitController,
    browser_title: &str,
    props: HelperPanelProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let driver_session = controller
        .helper_session_id()
        .and_then(|id| controller.session(id));
    let driver_status = driver_session.map(|session| session.status);
    let driver_running = driver_session.is_some();

    let header = div()
        .id("coupled-driver-header")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .h(px(crate::theme::PANEL_HEADER_HEIGHT_PX))
        .px_2p5()
        .border_b_1()
        .border_color(rgb(colors.accent_primary))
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
                        .text_color(rgb(colors.accent_primary))
                        .child("\u{25C6}"),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("Agent Driver · {browser_title}")),
                )
                .when_some(driver_status, |el, status| {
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
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.accent_primary))
                        .text_color(rgb(colors.accent_primary))
                        .child("browser.*"),
                )
                .child(
                    div()
                        .id("coupled-driver-new-session")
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
                                .border_color(rgb(colors.accent_primary))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(
                            "Start a fresh coupled Agent Driver session",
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
                ),
        );

    let body = if driver_running {
        props.pane.into_any_element()
    } else {
        let exited = controller
            .sessions()
            .iter()
            .rev()
            .find(|session| session.is_helper && session.pty_exited);
        let status_copy = format_helper_empty_state_copy(exited);
        super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "coupled-driver-empty",
                heading: None,
                body: gpui::SharedString::from(status_copy),
                action_id: "coupled-driver-launch-button",
                action_label: "Launch Agent Driver",
                action_tooltip: "Launch coupled Agent Driver terminal with browser.* tools",
                action_border_color: Some(colors.accent_primary),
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
        .id("coupled-agent-driver-panel")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(rgb(colors.accent_primary))
        .child(header)
        .child(body)
}

/// Formats the Helper panel empty-state body copy, including `error_message` when the exited Helper errored.
pub(crate) fn format_helper_empty_state_copy(
    exited_helper: Option<&owo_mux_core::Session>,
) -> String {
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
    fn helper_empty_state_copy_surfaces_error_message_or_fallback()
    -> Result<(), owo_mux_core::CoreError> {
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
