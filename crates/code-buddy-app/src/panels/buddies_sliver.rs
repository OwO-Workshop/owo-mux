use code_buddy_core::{
    ClamshellBehavior, CockpitController, KeepAliveSummary, PanelSlot, lid_safe_badge_label,
};
use gpui::{Context, FontWeight, MouseButton, SharedString, div, prelude::*, px, rgb};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Width in logical pixels of the top-right Keep Alive status popover card.
const KEEP_ALIVE_POPOVER_WIDTH_PX: f32 = 344.0;
/// Vertical offset placing the Keep Alive popover cleanly below the Buddies sliver border.
const KEEP_ALIVE_POPOVER_TOP_OFFSET_PX: f32 = theme::BUDDIES_SLIVER_HEIGHT_PX + 6.0;
/// Horizontal inset aligning the Keep Alive popover with the top-right chrome padding.
const KEEP_ALIVE_POPOVER_RIGHT_OFFSET_PX: f32 = 12.0;

/// Renders the Top-Middle Animal Buddies sliver, remote Lid-safe badges, Keep Alive toggle, and Tickets toggle.
pub(crate) fn render_buddies_sliver_panel(
    controller: &CockpitController,
    keep_alive: &KeepAliveSummary,
    popover_open: bool,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_id = controller.active_session_id();
    let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
    let keep_alive_accent = clamshell_accent_color(keep_alive.clamshell_behavior);

    let mut buddy_strip = div()
        .id("buddies-strip-scroll")
        .flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .overflow_x_scroll();

    for session in controller.sessions() {
        let session_id = session.id;
        let is_active = active_id == Some(session_id);
        let buddy_label = controller
            .buddy_for_session(session_id)
            .map_or("Buddy", |buddy| buddy.species.label());
        let lid_safe_badge = controller
            .hosts()
            .iter()
            .find(|host| host.id == session.host_id)
            .and_then(lid_safe_badge_label);

        buddy_strip = buddy_strip.child(
            div()
                .id(SharedString::from(format!(
                    "buddy-pill-{}",
                    session_id.raw()
                )))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_active {
                    rgb(theme::BORDER_ACCENT)
                } else {
                    rgb(theme::BORDER_SUBTLE)
                })
                .bg(if is_active {
                    rgb(theme::BG_SURFACE_ACTIVE)
                } else {
                    rgb(theme::BG_SURFACE)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        shell.focus_session_by_id(session_id, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(theme::BUDDY_STATUS_DOT_PX))
                        .rounded_full()
                        .bg(rgb(status_color(session.status))),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child(buddy_label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(session.title.clone()),
                )
                .when_some(lid_safe_badge, |el, badge_label| {
                    el.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(theme::BG_PANEL))
                            .border_1()
                            .border_color(rgb(theme::STATUS_RUNNING))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::STATUS_RUNNING))
                            .child(badge_label),
                    )
                }),
        );
    }

    if controller.sessions().is_empty() {
        buddy_strip = buddy_strip.child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Animal Buddies Sliver — spawn a Session to meet your Buddy"),
        );
    }

    div()
        .flex_shrink_0()
        .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .bg(rgb(theme::BG_PANEL))
        .border_b_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(buddy_strip)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(if keep_alive.enabled {
                            rgb(keep_alive_accent)
                        } else {
                            rgb(theme::BORDER_SUBTLE)
                        })
                        .bg(if keep_alive.enabled {
                            rgb(theme::BG_SURFACE_ACTIVE)
                        } else {
                            rgb(theme::BG_SURFACE)
                        })
                        .overflow_hidden()
                        .child(
                            div()
                                .id("toggle-keep-alive")
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.toggle_keep_alive(cx);
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(theme::BUDDY_STATUS_DOT_PX))
                                        .rounded_full()
                                        .bg(rgb(keep_alive_accent)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if keep_alive.enabled {
                                            rgb(theme::TEXT_PRIMARY)
                                        } else {
                                            rgb(theme::TEXT_SECONDARY)
                                        })
                                        .child(keep_alive.button_label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id("toggle-keep-alive-popover")
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .border_l_1()
                                .border_color(rgb(theme::BORDER_SUBTLE))
                                .bg(if popover_open {
                                    rgb(theme::BG_SURFACE_HOVER)
                                } else {
                                    rgb(theme::BG_SURFACE)
                                })
                                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.toggle_keep_alive_popover(cx);
                                    }),
                                )
                                .child(if popover_open { "▴" } else { "ⓘ" }),
                        ),
                )
                .child(
                    div()
                        .id("toggle-tickets-panel")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if tickets_visible {
                            rgb(theme::BG_SURFACE_ACTIVE)
                        } else {
                            rgb(theme::BG_SURFACE)
                        })
                        .border_1()
                        .border_color(rgb(theme::BORDER_SUBTLE))
                        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                shell.toggle_tickets_panel(cx);
                            }),
                        )
                        .child(if tickets_visible {
                            "Hide Tickets"
                        } else {
                            "Show Tickets"
                        }),
                ),
        )
}

/// Renders the anchored top-right Keep Alive popover displaying live AC/battery state,
/// honest macOS clamshell behavior, and remote Host Lid-safe persistence status.
pub(crate) fn render_keep_alive_popover(
    keep_alive: &KeepAliveSummary,
    keep_alive_error: Option<&str>,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let accent = clamshell_accent_color(keep_alive.clamshell_behavior);
    let display_label = if keep_alive.external_display_connected {
        "Connected"
    } else {
        "None detected"
    };
    let assertion_label = if keep_alive.enabled {
        "PreventUserIdleSystemSleep (active)"
    } else {
        "Inactive (unprivileged IOKit)"
    };
    let remote_hosts_joined = keep_alive.remote_lid_safe_hosts.join(", ");
    let remote_description = if keep_alive.remote_lid_safe_sessions > 0 {
        let noun = if keep_alive.remote_lid_safe_sessions == 1 {
            "Session"
        } else {
            "Sessions"
        };
        format!(
            "{} remote {noun} on {remote_hosts_joined} stay alive even when the MacBook Pro lid closes.",
            keep_alive.remote_lid_safe_sessions
        )
    } else {
        "Remote Host Sessions (for example ssh mini) display a Lid-safe badge and persist independently when the MacBook Pro lid closes."
            .to_string()
    };

    div()
        .id("keep-alive-popover")
        .absolute()
        .top(px(KEEP_ALIVE_POPOVER_TOP_OFFSET_PX))
        .right(px(KEEP_ALIVE_POPOVER_RIGHT_OFFSET_PX))
        .w(px(KEEP_ALIVE_POPOVER_WIDTH_PX))
        .p_3()
        .rounded_lg()
        .bg(rgb(theme::BG_PANEL))
        .border_1()
        .border_color(rgb(theme::BORDER_ACCENT))
        .flex()
        .flex_col()
        .gap_2p5()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Keep Alive Status"),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(theme::BG_SURFACE))
                                .border_1()
                                .border_color(rgb(accent))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(accent))
                                .child(if keep_alive.enabled { "Active" } else { "Off" }),
                        ),
                )
                .child(
                    div()
                        .id("close-keep-alive-popover")
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .hover(|style| {
                            style
                                .bg(rgb(theme::BG_SURFACE))
                                .text_color(rgb(theme::TEXT_PRIMARY))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                shell.toggle_keep_alive_popover(cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        .child(
            div()
                .p_2p5()
                .rounded_md()
                .bg(rgb(theme::BG_SURFACE))
                .border_1()
                .border_color(rgb(accent))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child(keep_alive.headline.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(keep_alive.lid_warning.clone()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(rgb(theme::BG_WINDOW))
                .border_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(render_status_row(
                    "Power Source",
                    keep_alive.power_source.label(),
                ))
                .child(render_status_row("External Display", display_label))
                .child(render_status_row("IOKit Assertion", assertion_label)),
        )
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(theme::BG_SURFACE))
                .border_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(theme::BG_PANEL))
                                .border_1()
                                .border_color(rgb(theme::STATUS_RUNNING))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme::STATUS_RUNNING))
                                .child(if remote_hosts_joined.is_empty() {
                                    "Lid-safe (remote)".to_string()
                                } else {
                                    format!("Lid-safe ({remote_hosts_joined})")
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Remote Host Persistence"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(remote_description),
                ),
        )
        .when_some(keep_alive_error.map(str::to_string), |el, error_msg| {
            el.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::BG_WINDOW))
                    .border_1()
                    .border_color(rgb(theme::STATUS_ERROR))
                    .text_xs()
                    .text_color(rgb(theme::STATUS_ERROR))
                    .child(error_msg),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .id("popover-toggle-keep-alive")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if keep_alive.enabled {
                            rgb(theme::BG_SURFACE_ACTIVE)
                        } else {
                            rgb(theme::ACCENT_PRIMARY)
                        })
                        .hover(|style| {
                            style.bg(if keep_alive.enabled {
                                rgb(theme::BG_SURFACE_HOVER)
                            } else {
                                rgb(theme::ACCENT_PRIMARY_HOVER)
                            })
                        })
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                shell.toggle_keep_alive(cx);
                            }),
                        )
                        .child(if keep_alive.enabled {
                            "Turn Off Keep Alive"
                        } else {
                            "Turn On Keep Alive"
                        }),
                )
                .child(
                    div()
                        .id("popover-refresh-power-status")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(theme::BG_SURFACE))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SUBTLE))
                        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                shell.refresh_keep_alive_environment(cx);
                            }),
                        )
                        .child("Refresh"),
                ),
        )
}

fn render_status_row(label: &'static str, value: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(label),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(value),
        )
}

const fn clamshell_accent_color(behavior: ClamshellBehavior) -> u32 {
    match behavior {
        ClamshellBehavior::IdleSleepAllowed => theme::STATUS_STOPPED,
        ClamshellBehavior::AppleClamshellSupported => theme::STATUS_RUNNING,
        ClamshellBehavior::IdleOnlyAcNoExternalDisplay
        | ClamshellBehavior::IdleOnlyOnBattery
        | ClamshellBehavior::IdleOnlyUnknownPower => theme::STATUS_ATTENTION,
    }
}
