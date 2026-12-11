use gpui::{Context, Entity, FontWeight, MouseButton, div, prelude::*, px, rgb, rgba};
use owo_mux_core::{CockpitController, SessionStatus, ThemeColors};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{
    TerminalPane, render_helper_terminal_sparkle_icon, simple_tooltip_builder, status_color,
};
use crate::theme;

/// Context metadata for a Brass+Brass Coupled Browser Driver terminal (`#679`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoupledBrowserDriverProps {
    /// Display title of the active Unified Browser (`WKWebView`) session in Col 2.
    pub(crate) session_title: String,
    /// Short agent/driver identifier surfaced in Row 1 header and Row 3 footer (e.g. `"claude"`, `"agy"`).
    pub(crate) driver_label: String,
}

/// Props for the docked always-on right-column pure terminal body (`#515`, `#618`, `#679`).
pub(crate) struct HelperPanelProps {
    /// Unified GPUI terminal pane entity hosting the docked Helper / Coupled Driver PTY.
    pub(crate) pane: Entity<TerminalPane>,
    /// Present when a Unified Browser (`WKWebView`) session is active in Col 2 (Brass+Brass coupling).
    pub(crate) coupled_driver: Option<CoupledBrowserDriverProps>,
}

/// Resolves the Row 2 Col 3 card border RGBA: Brass (`--accent-border`) when coupled to a Browser
/// session, or Purple (`--purple-border`) for Workspace Utility Drawers on Native PTY sessions (`#679`).
pub(crate) const fn right_column_card_border_rgba(
    is_coupled_browser: bool,
    colors: ThemeColors,
) -> u32 {
    if is_coupled_browser {
        theme::accent_card_border_rgba(colors)
    } else {
        theme::helper_card_border_rgba(colors)
    }
}

/// Formats the Row 1 Col 3 coupled-driver heading (`"<driver> · Browser Driver"`).
pub(crate) fn format_coupled_driver_heading(driver_label: &str) -> String {
    let label = driver_label.trim();
    if label.is_empty() {
        "Browser Driver".to_string()
    } else {
        format!("{label} · Browser Driver")
    }
}

/// Formats the Row 1 Col 3 coupled-driver subtitle (`"Coupled to <session>"`).
pub(crate) fn format_coupled_driver_subtitle(session_title: &str) -> String {
    let title = session_title.trim();
    if title.is_empty() {
        "Coupled to Browser".to_string()
    } else {
        format!("Coupled to {title}")
    }
}

/// Renders the Row 1 Col 3 (`56px`) Brass-bordered Coupled Browser Driver header card (`#679`).
pub(crate) fn render_coupled_driver_top_card(
    driver: &CoupledBrowserDriverProps,
    status: Option<SessionStatus>,
    colors: ThemeColors,
) -> impl IntoElement {
    let dot_color = status.map_or(colors.accent_primary, |s| status_color(s, colors));
    let accent_fg = theme::contrasting_accent_fg(colors, colors.bg_panel);

    div()
        .id("coupled-driver-header-card")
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
                .flex_row()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(rgb(dot_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(format_coupled_driver_heading(&driver.driver_label)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(10.5))
                                .text_color(rgb(colors.text_muted))
                                .child(format_coupled_driver_subtitle(&driver.session_title)),
                        ),
                ),
        )
        .child(
            div()
                .id("coupled-driver-badge")
                .flex_shrink_0()
                .h(px(20.0))
                .px_1p5()
                .rounded(px(5.0))
                .bg(rgba(theme::accent_soft_rgba(colors)))
                .border_1()
                .border_color(rgba(theme::accent_card_border_rgba(colors)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(accent_fg))
                .child("COUPLED"),
        )
}

/// Renders the docked always-on right-column pure terminal panel (`OwO Helper` in Purple mode
/// or `Agent Terminal` in Brass+Brass Coupled Driver mode) with zero synthetic bottom input boxes (`#679`).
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
    let is_coupled = props.coupled_driver.is_some();
    let accent_fg = theme::contrasting_accent_fg(colors, colors.bg_panel);

    let mut header_left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .overflow_hidden()
        .whitespace_nowrap();
    if !is_coupled {
        header_left =
            header_left.child(render_helper_terminal_sparkle_icon(colors.helper_accent, 14.0));
    }
    header_left = header_left
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_primary))
                .child(if is_coupled {
                    "Agent Terminal"
                } else {
                    "OwO Helper"
                }),
        )
        .when_some(helper_status, |el, status| {
            el.child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(rgb(status_color(status, colors))),
            )
        });

    let new_session_button = div()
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
        .bg(rgba(if is_coupled {
            theme::accent_soft_rgba(colors)
        } else {
            theme::helper_soft_rgba(colors)
        }))
        .border_1()
        .border_color(rgba(if is_coupled {
            theme::accent_card_border_rgba(colors)
        } else {
            theme::helper_card_border_rgba(colors)
        }))
        .text_color(rgb(if is_coupled {
            accent_fg
        } else {
            colors.helper_text
        }))
        .hover(move |style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(if is_coupled {
                    colors.accent_primary
                } else {
                    colors.helper_accent
                }))
                .text_color(rgb(colors.text_primary))
        })
        .tooltip(simple_tooltip_builder(
            if is_coupled {
                "Start a fresh Agent Driver terminal session"
            } else {
                "Start a fresh OwO Helper session"
            },
            colors,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.restart_helper_session(window, cx);
            }),
        )
        .child("+");

    let mut header_right = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(new_session_button);
    if !is_coupled {
        header_right = header_right.child(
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
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.helper_accent))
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
        );
    }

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
        .child(header_left)
        .child(header_right);

    let body = if helper_running {
        props.pane.into_any_element()
    } else {
        let exited_helper = controller
            .sessions()
            .iter()
            .rev()
            .find(|session| session.is_helper && session.pty_exited);
        let status_copy = if is_coupled {
            "Coupled Agent Terminal starts on demand. Focus or click Launch Driver to start."
                .to_string()
        } else {
            format_helper_empty_state_copy(exited_helper)
        };
        super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "right-drawer-helper-empty",
                heading: None,
                body: gpui::SharedString::from(status_copy),
                action_id: "helper-panel-launch-button",
                action_label: if is_coupled {
                    "Launch Driver"
                } else {
                    "Launch Helper"
                },
                action_tooltip: if is_coupled {
                    "Launch Coupled Agent Driver terminal"
                } else {
                    "Launch OwO Helper session"
                },
                action_border_color: Some(if is_coupled {
                    colors.accent_primary
                } else {
                    colors.helper_accent
                }),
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
        format_coupled_driver_heading, format_coupled_driver_subtitle,
        format_helper_empty_state_copy, right_column_card_border_rgba,
    };
    use crate::theme;
    use owo_mux_core::{CockpitController, Host, HostId, SessionStatus, ThemeColors, ThemePreset};

    #[test]
    fn right_column_border_switches_between_brass_coupled_and_purple_utility() {
        let colors = ThemeColors::from_preset(ThemePreset::OwoBrass);
        assert_eq!(
            right_column_card_border_rgba(true, colors),
            theme::accent_card_border_rgba(colors)
        );
        assert_eq!(
            right_column_card_border_rgba(false, colors),
            theme::helper_card_border_rgba(colors)
        );
        assert_ne!(
            right_column_card_border_rgba(true, colors),
            right_column_card_border_rgba(false, colors)
        );
        assert_eq!(format_coupled_driver_heading("claude"), "claude · Browser Driver");
        assert_eq!(format_coupled_driver_heading("  "), "Browser Driver");
        assert_eq!(format_coupled_driver_subtitle("OwO Engine"), "Coupled to OwO Engine");
        assert_eq!(format_coupled_driver_subtitle(""), "Coupled to Browser");
    }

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
