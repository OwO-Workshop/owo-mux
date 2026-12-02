use std::time::Duration;

use code_buddy_core::{
    CockpitController, ContextUsageLevel, HostKind, PanelSlot, SessionId, SessionStatus,
    ThemeColors, lid_safe_badge_label,
};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, ImageSource, MouseButton,
    SharedString, Window, div, img, prelude::*, pulsating_between, px, rgb,
};

use crate::buddy_sprites::BUDDY_SPRITE_LOGICAL_PX;
use crate::cockpit_shell::CockpitShell;
use crate::panels::buddies_sliver::{
    BUDDY_META_FONT_PX, BUDDY_META_LINE_HEIGHT_PX, render_lid_safe_badge,
    render_sidebar_footer_controls, resolve_buddy_sprite_source,
};
use crate::panels::{
    AmbientFooterProps, BuddiesSliverState, KeepAlivePanelProps, context_usage_color, status_color,
};
use crate::sidebar_rename::InlineSessionRename;
use crate::theme;

/// Maximum number of Sessions directly reachable via `Cmd+1..9` shortcuts.
const MAX_NUMBERED_SESSION_SHORTCUTS: usize = 9;
/// Maximum width in logical pixels of the inline remote Host badge on a Sidebar Session row (56 px fits short aliases like `mini` without starving the title column).
const HOST_BADGE_MAX_WIDTH_PX: f32 = 56.0;
/// Logical width in pixels of the inline Session rename caret indicator.
const INLINE_RENAME_CARET_WIDTH_PX: f32 = 1.5;
/// Logical height in pixels of the inline Session rename caret indicator (matches `text_sm`).
const INLINE_RENAME_CARET_HEIGHT_PX: f32 = 14.0;
/// Mouse click count threshold that triggers inline Session rename on a Sidebar row.
const DOUBLE_CLICK_COUNT: usize = 2;

/// Applies the shared breathing-opacity pulse animation when a Session needs attention (`RULE-027`).
fn apply_attention_pulse(
    indicator: Div,
    animation_id: String,
    status: SessionStatus,
) -> AnyElement {
    if status == SessionStatus::NeedsAttention {
        indicator
            .with_animation(
                SharedString::from(animation_id),
                Animation::new(Duration::from_millis(theme::ATTENTION_PULSE_DURATION_MS))
                    .repeat()
                    .with_easing(pulsating_between(
                        theme::ATTENTION_PULSE_MIN_OPACITY,
                        theme::ATTENTION_PULSE_MAX_OPACITY,
                    )),
                |el, opacity| el.opacity(opacity),
            )
            .into_any_element()
    } else {
        indicator.into_any_element()
    }
}

/// Renders a color-coded Sidebar status ring when inline Buddy sprites are hidden:
/// emerald (`Running`), pulsing amber (`NeedsAttention`), dimmed hollow ring (`Stopped`), or red (`Error`).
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

    apply_attention_pulse(
        filled_ring,
        format!("attention-ring-pulse-{}", session_id.raw()),
        status,
    )
}

/// Renders the compact corner status dot anchored to an inline Sidebar Buddy sprite.
fn render_buddy_status_dot(
    session_id: SessionId,
    status: SessionStatus,
    row_bg_hex: u32,
    colors: ThemeColors,
) -> AnyElement {
    let dot_color = status_color(status, colors);
    let base_dot = div()
        .absolute()
        .bottom_0()
        .right_0()
        .size(px(theme::SIDEBAR_BUDDY_STATUS_DOT_PX))
        .rounded_full();

    if status == SessionStatus::Stopped {
        return base_dot
            .bg(rgb(row_bg_hex))
            .border_2()
            .border_color(rgb(dot_color))
            .opacity(theme::STOPPED_RING_OPACITY)
            .into_any_element();
    }

    let filled_dot = base_dot
        .bg(rgb(dot_color))
        .border_1()
        .border_color(rgb(row_bg_hex));

    apply_attention_pulse(
        filled_dot,
        format!("buddy-attention-dot-pulse-{}", session_id.raw()),
        status,
    )
}

/// Renders an animated Fitness Frenzy Buddy sprite at exact 1:1 Retina pixel scale with a corner status dot
/// and click handler opening or toggling the floating Buddy character picker.
fn render_inline_buddy_sprite(
    session_id: SessionId,
    status: SessionStatus,
    sprite_source: Option<ImageSource>,
    row_bg_hex: u32,
    is_picker_target: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let sprite_element = match sprite_source {
        Some(source) => img(source)
            .size(px(BUDDY_SPRITE_LOGICAL_PX))
            .into_any_element(),
        None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
    };

    div()
        .id(SharedString::from(format!(
            "sidebar-buddy-sprite-{}",
            session_id.raw()
        )))
        .relative()
        .flex_shrink_0()
        .size(px(BUDDY_SPRITE_LOGICAL_PX))
        .rounded_md()
        .cursor_pointer()
        .when(is_picker_target, |el| {
            el.bg(rgb(colors.bg_surface_active))
                .border_1()
                .border_color(rgb(colors.border_accent))
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                shell.toggle_buddy_character_picker(
                    session_id,
                    f32::from(event.position.y),
                    window,
                    cx,
                );
            }),
        )
        .child(sprite_element)
        .child(render_buddy_status_dot(
            session_id, status, row_bg_hex, colors,
        ))
        .into_any_element()
}

/// Renders a compact bordered telemetry pill shared by context % and active subagent chips (`RULE-027`).
fn render_telemetry_badge(
    label: String,
    accent_color: u32,
    colors: ThemeColors,
) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_1()
        .rounded_sm()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(accent_color))
        .text_size(px(BUDDY_META_FONT_PX))
        .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(accent_color))
        .child(label)
}

/// Renders the Left Sidebar Panel listing Hosts, live Sessions with inline animated Buddies, and footer controls.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_sidebar_panel(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    active_rename: Option<&InlineSessionRename>,
    active_picker_session_id: Option<SessionId>,
    now_ms: u64,
    keep_alive_props: KeepAlivePanelProps<'_>,
    ambient_props: AmbientFooterProps,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let unread_count = controller.unread_attention_count();
    let buddies_visible = controller.is_panel_visible(PanelSlot::BuddiesSliver);
    let projected_buddies = if buddies_visible {
        buddies_state.controller.project_buddies(controller, now_ms)
    } else {
        Vec::new()
    };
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
        let session_host = hosts.iter().find(|host| host.id == session.host_id);
        let host_is_remote =
            session_host.is_some_and(|host| matches!(host.kind, HostKind::RemoteSsh { .. }));
        let host_badge = session.host_id.to_string();
        let lid_safe_badge = session_host.and_then(lid_safe_badge_label);

        let row_border_color = if is_active {
            colors.border_accent
        } else if session.unread_attention {
            colors.status_attention
        } else if session.status == SessionStatus::Error {
            colors.status_error
        } else {
            colors.bg_panel
        };
        let row_bg_hex = if is_active {
            colors.bg_surface_active
        } else {
            colors.bg_panel
        };

        let title_color = if session.status == SessionStatus::Stopped {
            colors.text_muted
        } else {
            colors.text_primary
        };

        let matching_buddy = projected_buddies
            .get(index)
            .filter(|buddy| buddy.session_id == session_id);

        let leading_indicator = if let Some(buddy) = matching_buddy {
            let sprite_source =
                resolve_buddy_sprite_source(buddy, &mut buddies_state.sprites, window, cx);
            render_inline_buddy_sprite(
                session_id,
                session.status,
                sprite_source,
                row_bg_hex,
                active_picker_session_id == Some(session_id),
                colors,
                cx,
            )
        } else {
            render_status_ring(session_id, session.status, colors)
        };

        let buddy_note = matching_buddy.and_then(|buddy| buddy.note.clone());
        let context_percent = session.telemetry.context_used_percent;
        let active_subagents = session
            .telemetry
            .active_subagents
            .filter(|&count| count > 0);
        let has_badge_row =
            lid_safe_badge.is_some() || context_percent.is_some() || active_subagents.is_some();
        let has_meta_line = has_badge_row || buddy_note.is_some();
        let row_rename = active_rename.filter(|state| state.session_id() == session_id);

        let title_element: AnyElement = if let Some(rename_state) = row_rename {
            let input_content: AnyElement = if rename_state.is_all_selected() {
                div()
                    .px_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.accent_primary))
                    .text_color(rgb(colors.text_primary))
                    .truncate()
                    .child(rename_state.draft().to_string())
                    .into_any_element()
            } else {
                let (before, after) = rename_state.split_at_cursor();
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(before.to_string())
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(INLINE_RENAME_CARET_WIDTH_PX))
                            .h(px(INLINE_RENAME_CARET_HEIGHT_PX))
                            .bg(rgb(colors.border_accent)),
                    )
                    .child(after.to_string())
                    .into_any_element()
            };
            div()
                .id(SharedString::from(format!(
                    "sidebar-rename-input-{}",
                    session_id.raw()
                )))
                .w_full()
                .min_w_0()
                .px_1()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_accent))
                .text_sm()
                .text_color(rgb(colors.text_primary))
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.focus_inline_rename_input(window, cx);
                    }),
                )
                .child(input_content)
                .into_any_element()
        } else {
            div()
                .text_sm()
                .text_color(rgb(title_color))
                .truncate()
                .child(session.title.clone())
                .into_any_element()
        };

        let mut title_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(title_element);

        if has_meta_line {
            let mut meta_col = div()
                .flex()
                .flex_col()
                .items_start()
                .gap_0p5()
                .min_w_0()
                .w_full();
            if has_badge_row {
                let mut badge_row = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden();
                if let Some(percent) = context_percent {
                    let level_color =
                        context_usage_color(ContextUsageLevel::from_percent(percent), colors);
                    badge_row = badge_row.child(render_telemetry_badge(
                        format!("{percent}%"),
                        level_color,
                        colors,
                    ));
                }
                if let Some(subagent_count) = active_subagents {
                    badge_row = badge_row.child(render_telemetry_badge(
                        format!("⚡{subagent_count}"),
                        colors.border_accent,
                        colors,
                    ));
                }
                if let Some(badge_label) = lid_safe_badge {
                    badge_row = badge_row.child(render_lid_safe_badge(badge_label, true, colors));
                }
                meta_col = meta_col.child(badge_row);
            }
            if let Some(note) = buddy_note {
                meta_col = meta_col.child(
                    div()
                        .max_w_full()
                        .min_w_0()
                        .whitespace_nowrap()
                        .truncate()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(colors.bg_window))
                        .text_size(px(BUDDY_META_FONT_PX))
                        .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                        .text_color(rgb(colors.text_secondary))
                        .child(note),
                );
            }
            title_column = title_column.child(meta_col);
        }

        let row = div()
            .id(SharedString::from(format!(
                "sidebar-session-{}",
                session_id.raw()
            )))
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px_2()
            .when(matching_buddy.is_some(), |el| el.py_0p5())
            .when(matching_buddy.is_none(), |el| el.py_1p5())
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(row_border_color))
            .bg(rgb(row_bg_hex))
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= DOUBLE_CLICK_COUNT {
                        shell.start_session_rename(session_id, window, cx);
                    } else {
                        shell.focus_session_by_id(session_id, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    shell.open_sidebar_context_menu(session_id, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_1()
                    .min_w_0()
                    .child(leading_indicator)
                    .child(title_column),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_shrink_0()
                    .when(!remote_hosts.is_empty(), |el| {
                        el.child(
                            div()
                                .max_w(px(HOST_BADGE_MAX_WIDTH_PX))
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

    if buddies_visible {
        for evicted in buddies_state.sprites.drain_evicted_custom_images() {
            evicted.remove_asset(cx);
        }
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

    let footer_controls =
        render_sidebar_footer_controls(controller, keep_alive_props, ambient_props, colors, cx);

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
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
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
                        .flex()
                        .items_center()
                        .gap_1p5()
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
                        )
                        .child(
                            div()
                                .id("sidebar-collapse-button")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_sidebar_panel(window, cx);
                                    }),
                                )
                                .child("«"),
                        ),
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
        .child(footer_controls)
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child("⌘1..9 • ⌘↑↓ • ⌘⇧U • ⌘N • ⌘B"),
        )
}
