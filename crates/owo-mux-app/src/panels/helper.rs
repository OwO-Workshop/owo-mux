use gpui::{
    Context, Div, Entity, FontWeight, MouseButton, Stateful, div, prelude::*, px, rgb, rgba,
};
use owo_mux_core::{CockpitController, ContextPluginId, SessionStatus, ThemeColors};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{TerminalPane, simple_tooltip_builder, status_color};
use crate::theme;

/// Props for the docked always-on `OwO Helper` / coupled Browser Driver Right Panel body (`#515`, `#618`, `#679`).
pub(crate) struct HelperPanelProps {
    /// Unified GPUI terminal pane entity hosting the docked Helper or coupled Agent Driver PTY.
    pub(crate) pane: Entity<TerminalPane>,
}

/// Context describing the active Unified Browser (`WKWebView`) session coupled to Col 3's Agent Driver (`#679`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoupledBrowserDriverProps<'a> {
    /// Active coding agent profile or command label (e.g. `"claude"`).
    pub(crate) agent_label: &'a str,
    /// Human-readable title of the active Browser session coupled in Col 2.
    pub(crate) session_title: &'a str,
}

/// Resolves the Row 2 Col 3 card border RGBA token: Brass (`--accent-border`) when coupled to a
/// Unified Browser session, or Purple (`--purple-border`) when showing Workspace Utility Drawers.
pub(crate) const fn right_drawer_body_border_rgba(
    coupled_driver: bool,
    colors: ThemeColors,
) -> u32 {
    if coupled_driver {
        theme::accent_card_border_rgba(colors)
    } else {
        theme::helper_card_border_rgba(colors)
    }
}

/// Resolves the Row 3 Col 3 quiet monospace footer copy for either Coupled Driver or Purple utility mode.
pub(crate) fn right_drawer_footer_status(
    coupled_driver: Option<&CoupledBrowserDriverProps<'_>>,
    active_plugin: &ContextPluginId,
    helper_running: bool,
) -> String {
    if let Some(driver) = coupled_driver {
        let agent = normalized_driver_agent_label(driver.agent_label);
        return format!("\u{21c4} coupled: {agent}");
    }
    match active_plugin {
        ContextPluginId::Helper if helper_running => "OwO Helper · ready".to_string(),
        ContextPluginId::Helper => "OwO Helper · idle".to_string(),
        ContextPluginId::Tickets => "Tickets · synced".to_string(),
        ContextPluginId::Artifacts => "Artifacts · local".to_string(),
        ContextPluginId::Dictation => "Dictation · ⌘O".to_string(),
        ContextPluginId::Wasm(_) => "WASM · sandbox".to_string(),
    }
}

/// Normalizes an agent label for Coupled Browser Driver chrome, falling back to `"agent"` when blank.
fn normalized_driver_agent_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() { "agent" } else { trimmed }
}

/// Renders the `56px` Row 1 Col 3 Brass-bordered Coupled Browser Driver header card (`#679`).
pub(crate) fn render_coupled_driver_top_card(
    driver: &CoupledBrowserDriverProps<'_>,
    colors: ThemeColors,
) -> Stateful<Div> {
    let agent = normalized_driver_agent_label(driver.agent_label);
    let session = driver.session_title.trim();
    let session_label = if session.is_empty() {
        "Browser"
    } else {
        session
    };
    let brass_fg = theme::contrasting_accent_fg(colors, colors.bg_panel);

    div()
        .id("right-drawer-coupled-driver-header")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .h(px(theme::PANEL_HEADER_HEIGHT_PX))
        .px_3()
        .rounded(px(theme::INSET_CARD_RADIUS_PX))
        .border_1()
        .border_color(rgba(theme::accent_card_border_rgba(colors)))
        .bg(rgb(colors.bg_panel))
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.0))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("{agent} · Browser Driver")),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(10.5))
                        .text_color(rgb(colors.text_muted))
                        .child(format!("Coupled to {session_label}")),
                ),
        )
        .child(
            div()
                .id("right-drawer-coupled-badge")
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded(px(5.0))
                .bg(rgba(theme::accent_soft_rgba(colors)))
                .border_1()
                .border_color(rgba(theme::accent_card_border_rgba(colors)))
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(brass_fg))
                .child("COUPLED"),
        )
}

/// Renders the docked pure-terminal panel inside the Right Drawer for either Global `OwO Helper`
/// (Purple accent) or a Brass+Brass coupled Browser `Agent Terminal` (`#679`).
pub(crate) fn render_helper_context_panel(
    controller: &CockpitController,
    props: HelperPanelProps,
    coupled_driver: Option<&CoupledBrowserDriverProps<'_>>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let helper_session = controller
        .helper_session_id()
        .and_then(|id| controller.session(id));
    let helper_status = helper_session.map(|session| session.status);
    let helper_running = helper_session.is_some();
    let is_coupled = coupled_driver.is_some();
    let (glyph, title, glyph_color, btn_bg, btn_border, btn_fg, hover_border, new_tooltip) =
        if is_coupled {
            (
                "\u{25c6}",
                "Agent Terminal",
                colors.accent_primary,
                theme::accent_soft_rgba(colors),
                theme::accent_card_border_rgba(colors),
                theme::contrasting_accent_fg(colors, colors.bg_panel),
                colors.accent_primary,
                "Start a fresh Agent Driver session",
            )
        } else {
            (
                "\u{2726}",
                "OwO Helper",
                colors.helper_accent,
                theme::helper_soft_rgba(colors),
                theme::helper_card_border_rgba(colors),
                colors.helper_text,
                colors.helper_accent,
                "Start a fresh OwO Helper session",
            )
        };

    let header = div()
        .id("right-drawer-helper-header")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .h(px(theme::ROW2_SUB_BAR_HEIGHT_PX))
        .px_3()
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
                        .text_color(rgb(glyph_color))
                        .child(glyph),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(title),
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
                        .h(px(24.0))
                        .px_2()
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(rgba(btn_bg))
                        .border_1()
                        .border_color(rgba(btn_border))
                        .text_color(rgb(btn_fg))
                        .hover(move |style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(hover_border))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(new_tooltip, colors))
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
                        .h(px(24.0))
                        .px_2()
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_color(rgb(colors.text_secondary))
                        .hover(move |style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(hover_border))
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
        let (action_label, action_tooltip) = if is_coupled {
            ("Launch Driver", "Launch coupled Agent Driver terminal")
        } else {
            ("Launch Helper", "Launch OwO Helper session")
        };
        super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "right-drawer-helper-empty",
                heading: None,
                body: gpui::SharedString::from(status_copy),
                action_id: "helper-panel-launch-button",
                action_label,
                action_tooltip,
                action_border_color: Some(glyph_color),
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
    use super::{
        CoupledBrowserDriverProps, format_helper_empty_state_copy, right_drawer_body_border_rgba,
        right_drawer_footer_status,
    };
    use crate::theme;
    use owo_mux_core::{
        CockpitController, ContextPluginId, Host, HostId, SessionStatus, ThemeColors, ThemePreset,
    };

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

    #[test]
    fn right_drawer_context_switches_brass_vs_purple_borders_and_footer_copy() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            assert_eq!(
                right_drawer_body_border_rgba(true, colors),
                theme::accent_card_border_rgba(colors)
            );
            assert_eq!(
                right_drawer_body_border_rgba(false, colors),
                theme::helper_card_border_rgba(colors)
            );
        }

        let driver = CoupledBrowserDriverProps {
            agent_label: "claude",
            session_title: "OwO Print",
        };
        assert_eq!(
            right_drawer_footer_status(Some(&driver), &ContextPluginId::Tickets, true),
            "\u{21c4} coupled: claude"
        );
        assert_eq!(
            right_drawer_footer_status(None, &ContextPluginId::Tickets, true),
            "Tickets · synced"
        );
        assert_eq!(
            right_drawer_footer_status(None, &ContextPluginId::Helper, true),
            "OwO Helper · ready"
        );
        assert_eq!(
            right_drawer_footer_status(None, &ContextPluginId::Helper, false),
            "OwO Helper · idle"
        );
    }

    #[test]
    fn helper_and_coupled_driver_render_pure_terminal_without_synthetic_input_boxes() {
        let source = include_str!("helper.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(prod.contains("props.pane.into_any_element()"));
        for forbidden in [
            "helper-input",
            "composer",
            "Send\"",
            "Dictate\"",
            "Enter to send",
        ] {
            assert!(
                !prod.contains(forbidden),
                "pure right-column terminal must not contain synthetic input chrome `{forbidden}`"
            );
        }
    }
}
