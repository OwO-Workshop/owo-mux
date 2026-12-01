use std::time::Duration;

use code_buddy_core::{CockpitController, HostKind, SessionId, SessionStatus, ThemeColors};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, MouseButton, SharedString, div, prelude::*,
    pulsating_between, px, rgb,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Maximum number of Sessions directly reachable via `Cmd+1..9` shortcuts.
const MAX_NUMBERED_SESSION_SHORTCUTS: usize = 9;

/// Renders a color-coded Sidebar status ring: emerald (`Running`), pulsing amber
/// (`NeedsAttention`), dimmed hollow ring (`Stopped`), or red (`Error`).
fn render_status_ring(
    session_id: SessionId,
    status: SessionStatus,
    colors: ThemeColors,
) -> AnyElement {
    let ring_color = status_color(status, colors);
    let base_ring = div()
        .flex_shrink_0()
        .size(px(theme::SIDEBAR_STATUS_RING_PX))
        .rounded_full()
        .border_2()
        .border_color(rgb(ring_color));

    if status == SessionStatus::Stopped {
        return base_ring
            .opacity(theme::STOPPED_RING_OPACITY)
            .into_any_element();
    }

    let filled_ring = base_ring.flex().items_center().justify_center().child(
        div()
            .size(px(theme::SIDEBAR_STATUS_CORE_PX))
            .rounded_full()
            .bg(rgb(ring_color)),
    );

    if status == SessionStatus::NeedsAttention {
        return filled_ring
            .with_animation(
                SharedString::from(format!("attention-ring-pulse-{}", session_id.raw())),
                Animation::new(Duration::from_millis(theme::ATTENTION_PULSE_DURATION_MS))
                    .repeat()
                    .with_easing(pulsating_between(
                        theme::ATTENTION_PULSE_MIN_OPACITY,
                        theme::ATTENTION_PULSE_MAX_OPACITY,
                    )),
                |ring, opacity| ring.opacity(opacity),
            )
            .into_any_element();
    }

    filled_ring.into_any_element()
}

/// Renders the Left Sidebar Panel listing Hosts and live Sessions.
pub(crate) fn render_sidebar_panel(
    controller: &CockpitController,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let unread_count = controller.unread_attention_count();
    let hosts = controller.hosts();
    let remote_hosts: Vec<_> = hosts
        .iter()
        .filter(|host| matches!(host.kind, HostKind::RemoteSsh { .. }))
        .collect();
    let host_summary = if hosts.len() <= 1 {
        hosts.first().map_or_else(
            || "Host: local".to_string(),
            |host| match host.kind {
                HostKind::Local => format!("Host: {} (local)", host.id),
                HostKind::RemoteSsh { .. } => format!("Host: {} (ssh)", host.id),
            },
        )
    } else {
        let labels: Vec<&str> = hosts.iter().map(|host| host.id.as_str()).collect();
        format!("Hosts: {}", labels.join(" • "))
    };

    let mut session_list = div()
        .id("sidebar-session-list")
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll();

    for (index, session) in sessions.iter().enumerate() {
        let is_active = active_id == Some(session.id);
        let session_id = session.id;
        let shortcut_hint = if index < MAX_NUMBERED_SESSION_SHORTCUTS {
            format!("⌘{}", index + 1)
        } else {
            String::new()
        };
        let host_is_remote = hosts
            .iter()
            .find(|host| host.id == session.host_id)
            .is_some_and(|host| matches!(host.kind, HostKind::RemoteSsh { .. }));
        let host_badge = session.host_id.to_string();

        let row_border_color = if is_active {
            colors.border_accent
        } else if session.unread_attention {
            colors.status_attention
        } else if session.status == SessionStatus::Error {
            colors.status_error
        } else {
            colors.bg_panel
        };

        let title_color = if session.status == SessionStatus::Stopped {
            colors.text_muted
        } else {
            colors.text_primary
        };

        let row = div()
            .id(SharedString::from(format!(
                "sidebar-session-{}",
                session_id.raw()
            )))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(row_border_color))
            .bg(if is_active {
                rgb(colors.bg_surface_active)
            } else {
                rgb(colors.bg_panel)
            })
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    shell.focus_session_by_id(session_id, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .child(render_status_ring(session_id, session.status, colors))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(title_color))
                            .truncate()
                            .child(session.title.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .when(!remote_hosts.is_empty(), |el| {
                        el.child(
                            div()
                                .max_w(px(64.0))
                                .truncate()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(if host_is_remote {
                                    colors.bg_surface_active
                                } else {
                                    colors.bg_surface
                                }))
                                .text_xs()
                                .text_color(rgb(if host_is_remote {
                                    colors.border_accent
                                } else {
                                    colors.text_secondary
                                }))
                                .child(host_badge),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child(shortcut_hint),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "close-session-{}",
                                session_id.raw()
                            )))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .hover(|style| {
                                style
                                    .bg(rgb(colors.bg_surface))
                                    .text_color(rgb(colors.text_primary))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, _window, cx| {
                                    cx.stop_propagation();
                                    shell.close_session_by_id(session_id, cx);
                                }),
                            )
                            .child("×"),
                    ),
            );

        session_list = session_list.child(row);
    }

    if sessions.is_empty() {
        session_list = session_list.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child("No active Sessions. Press ⌘N or click + New."),
        );
    }

    div()
        .flex_shrink_0()
        .w(px(theme::SIDEBAR_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(colors.bg_panel))
        .border_r_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("Code Buddy"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(host_summary),
                        ),
                )
                .child(
                    div()
                        .id("new-session-button")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors.accent_primary))
                        .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                shell.spawn_new_session(window, cx);
                            }),
                        )
                        .child("+ New"),
                ),
        )
        .when(!remote_hosts.is_empty(), |el| {
            let mut remote_bar = div()
                .flex_shrink_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle));
            for remote_host in &remote_hosts {
                let host_id = remote_host.id.clone();
                let button_label = format!("+ {}", remote_host.id);
                remote_bar = remote_bar.child(
                    div()
                        .id(SharedString::from(format!(
                            "new-remote-session-{}",
                            remote_host.id
                        )))
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, window, cx| {
                                shell.spawn_new_session_on_host(host_id.clone(), window, cx);
                            }),
                        )
                        .child(button_label),
                );
            }
            el.child(remote_bar)
        })
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .pt_2()
                .pb_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_secondary))
                        .child(format!("SESSIONS ({})", sessions.len())),
                )
                .when(unread_count > 0, |el| {
                    el.child(
                        div()
                            .id("unread-attention-badge")
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(rgb(colors.status_attention))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(colors.bg_window))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|shell, _, window, cx| {
                                    shell.jump_next_attention_session(window, cx);
                                }),
                            )
                            .child(format!("{unread_count} • ⌘⇧U")),
                    )
                }),
        )
        .child(session_list)
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child("⌘1..9 • ⌘⌥↑↓ • ⌘⇧U • ⌘N • ⌘B"),
        )
}
