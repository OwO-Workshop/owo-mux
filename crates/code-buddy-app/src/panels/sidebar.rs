use std::time::Duration;

use code_buddy_core::{CockpitController, HostKind, SessionId, SessionStatus};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, MouseButton, SharedString, div, prelude::*,
    pulsating_between, px, rgb,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Maximum number of Sessions directly reachable via `Cmd+1..9` shortcuts.
const MAX_NUMBERED_SESSION_SHORTCUTS: usize = 9;

/// Renders a color-coded Sidebar status ring: solid green (`Running`), pulsing amber
/// (`NeedsAttention`), dimmed hollow ring (`Stopped`), or solid red (`Error`).
fn render_status_ring(session_id: SessionId, status: SessionStatus) -> AnyElement {
    let ring_color = status_color(status);

    match status {
        SessionStatus::Running | SessionStatus::Error => div()
            .flex_shrink_0()
            .size(px(theme::SIDEBAR_STATUS_RING_PX))
            .rounded_full()
            .border_2()
            .border_color(rgb(ring_color))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(theme::SIDEBAR_STATUS_CORE_PX))
                    .rounded_full()
                    .bg(rgb(ring_color)),
            )
            .into_any_element(),
        SessionStatus::NeedsAttention => div()
            .flex_shrink_0()
            .size(px(theme::SIDEBAR_STATUS_RING_PX))
            .rounded_full()
            .border_2()
            .border_color(rgb(ring_color))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(theme::SIDEBAR_STATUS_CORE_PX))
                    .rounded_full()
                    .bg(rgb(ring_color)),
            )
            .with_animation(
                SharedString::from(format!("attention-ring-pulse-{}", session_id.raw())),
                Animation::new(Duration::from_millis(theme::ATTENTION_PULSE_DURATION_MS))
                    .repeat()
                    .with_easing(pulsating_between(theme::ATTENTION_PULSE_MIN_OPACITY, 1.0)),
                |ring, opacity| ring.opacity(opacity),
            )
            .into_any_element(),
        SessionStatus::Stopped => div()
            .flex_shrink_0()
            .size(px(theme::SIDEBAR_STATUS_RING_PX))
            .rounded_full()
            .border_2()
            .border_color(rgb(ring_color))
            .opacity(theme::STOPPED_RING_OPACITY)
            .into_any_element(),
    }
}

/// Renders the Left Sidebar Panel listing Hosts and live Sessions.
pub(crate) fn render_sidebar_panel(
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let unread_count = controller.unread_attention_count();
    let host_summary = controller.hosts().first().map_or_else(
        || "Host: local".to_string(),
        |host| match host.kind {
            HostKind::Local => format!("Host: {} (local)", host.id),
            HostKind::RemoteSsh { .. } => format!("Host: {} (ssh)", host.id),
        },
    );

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

        let row_border_color = if is_active {
            theme::BORDER_ACCENT
        } else if session.unread_attention {
            theme::STATUS_ATTENTION
        } else if session.status == SessionStatus::Error {
            theme::STATUS_ERROR
        } else {
            theme::BG_PANEL
        };

        let title_color = if session.status == SessionStatus::Stopped {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_PRIMARY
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
                rgb(theme::BG_SURFACE_ACTIVE)
            } else {
                rgb(theme::BG_PANEL)
            })
            .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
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
                    .child(render_status_ring(session_id, session.status))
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
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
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
                            .text_color(rgb(theme::TEXT_MUTED))
                            .hover(|style| {
                                style
                                    .bg(rgb(theme::BG_SURFACE))
                                    .text_color(rgb(theme::TEXT_PRIMARY))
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
                .bg(rgb(theme::BG_SURFACE))
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child("No active Sessions. Press ⌘N or click + New."),
        );
    }

    div()
        .flex_shrink_0()
        .w(px(theme::SIDEBAR_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(theme::BG_PANEL))
        .border_r_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                .border_b_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Code Buddy"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(host_summary),
                        ),
                )
                .child(
                    div()
                        .id("new-session-button")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(theme::ACCENT_PRIMARY))
                        .hover(|style| style.bg(rgb(theme::ACCENT_PRIMARY_HOVER)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                shell.spawn_new_session(window, cx);
                            }),
                        )
                        .child("+ New"),
                ),
        )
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
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(format!("SESSIONS ({})", sessions.len())),
                )
                .when(unread_count > 0, |el| {
                    el.child(
                        div()
                            .id("unread-attention-badge")
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(rgb(theme::STATUS_ATTENTION))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(theme::BG_WINDOW))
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
                .border_color(rgb(theme::BORDER_SUBTLE))
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("⌘1..9 • ⌘⌥↑↓ • ⌘⇧U • ⌘N • ⌘B"),
        )
}
