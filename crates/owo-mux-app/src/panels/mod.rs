mod ambient_sliver;
mod artifact_webview;
mod buddies_sliver;
mod command_palette;
mod session_tracker;
mod sidebar;
mod status_bar;
mod system_monitor;
mod tickets;
mod toast_overlay;

use gpui::{
    AnyView, App, Context, CursorStyle, FontWeight, MouseButton, Render, SharedString, Window, div,
    prelude::*, px, rgb,
};
use owo_mux_core::{
    CockpitController, ContextUsageLevel, RightDrawerTab, SessionStatus, ThemeColors,
};

use crate::cockpit_shell::CockpitShell;
use crate::theme;

pub(crate) use ambient_sliver::{
    AmbientSliverHost, build_ambient_frame_image, render_ambient_sliver,
    render_ambient_style_popover_overlay,
};
pub(crate) use artifact_webview::{
    ArtifactListProps, ArtifactPanelHost, render_artifact_tab_content,
};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, BuddyCharacterPickerState, BuddyCharacterPickerViewport,
    active_builtin_icon_for_session, apply_buddy_picker_sprite, render_buddy_character_picker,
    resolve_icon_sprite_source, select_buddy_picker_custom_tab, select_buddy_picker_pack,
    toggle_buddy_character_picker,
};
pub(crate) use command_palette::{CommandPaletteState, render_command_palette};
pub(crate) use session_tracker::{SessionTrackerState, render_session_tracker};
#[cfg(test)]
pub(crate) use sidebar::SidebarSpanKind;
pub(crate) use sidebar::{
    DEFAULT_NEW_FOLDER_NAME, SessionDragReorderState, SidebarContextMenuTarget, SidebarDropTarget,
    SidebarItemSpan, drop_slot_to_target_index, render_sidebar_panel, resolve_default_spawn_host,
};
pub(crate) use status_bar::{STATUS_BAR_HEIGHT_PX, render_status_bar};
pub(crate) use system_monitor::{
    MonitorHostPill, SystemMonitorRenderProps, SystemMonitorState, render_system_monitor_modal,
};
pub(crate) use tickets::{
    RunbookPopoverViewport, TicketDetailModalState, TicketsPanelState, ZoomModalState,
    ZoomModalViewport, detect_installed_agents, render_runbook_step_popover,
    render_ticket_detail_modal, render_tickets_kanban_modal, render_tickets_tab_content,
};
pub(crate) use toast_overlay::{
    MacOsBellPlayer, detect_completed_tickets, error_should_offer_configure_hosts,
    render_toast_overlay,
};

/// Diameter in logical pixels of the status indicator dot on right-drawer tab pills (6 px matches `TICKET_STATUS_DOT_PX` alongside `text_xs` labels).
const DRAWER_TAB_INDICATOR_DOT_PX: f32 = 6.0;

/// Reusable theme-aware GPUI hover tooltip view shared across Sidebar, Buddy picker, and upcoming rail/palette controls (`RULE-027`).
///
/// Wraps the tooltip bubble in bottom padding (`pb_1`) for breathing space above pointers near the bottom window edge.
/// Every element attaching `.tooltip(...)` MUST also declare `.hover(...)` so GPUI 0.2.2 refreshes and dismisses tooltips on mouse-leave under 0 Hz idle.
pub(crate) struct SimpleTooltip {
    /// Human-readable tooltip copy rendered inside the themed bubble.
    text: SharedString,
    /// Active cockpit theme colors captured when the tooltip view is constructed.
    colors: ThemeColors,
}

impl SimpleTooltip {
    /// Constructs a theme-aware tooltip view for `text`.
    pub(crate) fn new(text: impl Into<SharedString>, colors: ThemeColors) -> Self {
        Self {
            text: text.into(),
            colors,
        }
    }
}

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().pb_1().child(
            div()
                .max_w(px(theme::TOOLTIP_MAX_WIDTH_PX))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(self.colors.bg_surface))
                .border_1()
                .border_color(rgb(self.colors.border_accent))
                .shadow_md()
                .text_xs()
                .text_color(rgb(self.colors.text_primary))
                .child(self.text.clone()),
        )
    }
}

/// Builds a GPUI `.tooltip(...)` closure producing a themed `SimpleTooltip` view (`RULE-027`).
///
/// Callers MUST pair `.tooltip(simple_tooltip_builder(...))` with `.hover(...)` so GPUI 0.2.2 triggers a prepaint refresh and dismisses the tooltip immediately on mouse-leave.
pub(crate) fn simple_tooltip_builder(
    text: impl Into<SharedString>,
    colors: ThemeColors,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| {
        let label = text.clone();
        cx.new(|_cx| SimpleTooltip::new(label, colors)).into()
    }
}

/// Maps a `SessionStatus` to its corresponding RGB hex color from `ThemeColors`.
pub(crate) const fn status_color(status: SessionStatus, colors: ThemeColors) -> u32 {
    match status {
        SessionStatus::Running => colors.status_running,
        SessionStatus::NeedsAttention => colors.status_attention,
        SessionStatus::Stopped => colors.status_stopped,
        SessionStatus::Error => colors.status_error,
    }
}

/// Maps a `ContextUsageLevel` to its green/orange/red RGB hex color from `ThemeColors`.
pub(crate) const fn context_usage_color(level: ContextUsageLevel, colors: ThemeColors) -> u32 {
    match level {
        ContextUsageLevel::Low => colors.status_running,
        ContextUsageLevel::Moderate => colors.context_warn,
        ContextUsageLevel::High => colors.status_error,
    }
}

/// Bundled state passed into `render_right_drawer` for the unified collapsible right-hand drawer.
pub(crate) struct RightDrawerProps<'a> {
    /// Currently visible right-drawer tab (`Tickets` or `Artifact`).
    pub(crate) active_tab: RightDrawerTab,
    /// Clamped logical drawer width sized for `active_tab`.
    pub(crate) width_px: f32,
    /// Whether the user is actively dragging the left-edge resize divider.
    pub(crate) is_resizing: bool,
    /// Tickets panel caches, filter, and dispatch launcher state.
    pub(crate) tickets: &'a TicketsPanelState,
    /// Current monotonic millisecond clock reading for relative sync age and spinner framing.
    pub(crate) now_ms: u64,
    /// Active-Session discovered HTML artifacts and inline loading/error banners for the Artifacts tab.
    pub(crate) artifact_list: ArtifactListProps<'a>,
}

/// Renders the unified collapsible right-hand drawer with a draggable left-edge resize handle
/// and segmented `Tickets | Artifacts` header switcher.
pub(crate) fn render_right_drawer(
    controller: &CockpitController,
    props: RightDrawerProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let tickets_count = props.tickets.cached_grouped.total_count();
    let active_discovered_count = props.artifact_list.items.len();
    let tickets_syncing = props.tickets.is_syncing();
    let artifacts_loading = props.artifact_list.loading_status.is_some();
    let tickets_active = props.active_tab == RightDrawerTab::Tickets;
    let artifacts_active = props.active_tab == RightDrawerTab::Artifact;

    let body = match props.active_tab {
        RightDrawerTab::Tickets => {
            render_tickets_tab_content(controller, props.tickets, props.now_ms, colors, cx)
                .into_any_element()
        }
        RightDrawerTab::Artifact => {
            render_artifact_tab_content(props.artifact_list, colors, cx).into_any_element()
        }
    };

    let resize_handle = div()
        .id("right-drawer-resize-handle")
        .flex_shrink_0()
        .w(px(theme::RIGHT_DRAWER_DIVIDER_WIDTH_PX))
        .h_full()
        .cursor(CursorStyle::ResizeColumn)
        .border_l_1()
        .border_color(if props.is_resizing {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .bg(if props.is_resizing {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_panel)
        })
        .when(props.is_resizing, |el| el.border_l_2())
        .hover(|style| {
            style
                .border_color(rgb(colors.border_accent))
                .bg(rgb(colors.bg_surface_hover))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                shell.handle_right_drawer_resize_mouse_down(event, window, cx);
            }),
        );

    div()
        .id("unified-right-drawer")
        .flex_shrink_0()
        .w(px(props.width_px))
        .h_full()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .bg(rgb(colors.bg_panel))
        .child(resize_handle)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_shrink_0()
                        .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                        .px_2p5()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgb(colors.border_subtle))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .p_0p5()
                                .gap_0p5()
                                .rounded_md()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .child(render_drawer_tab_button(
                                    "right-drawer-tab-tickets",
                                    RightDrawerTab::Tickets,
                                    tickets_active,
                                    Some(tickets_count),
                                    tickets_syncing.then_some(colors.border_accent),
                                    colors,
                                    cx,
                                ))
                                .child(render_drawer_tab_button(
                                    "right-drawer-tab-artifacts",
                                    RightDrawerTab::Artifact,
                                    artifacts_active,
                                    (active_discovered_count > 0)
                                        .then_some(active_discovered_count),
                                    artifacts_loading.then_some(colors.border_accent),
                                    colors,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("right-drawer-system-monitor-button")
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .bg(rgb(colors.bg_surface))
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .hover(|style| {
                                            style
                                                .bg(rgb(colors.bg_surface_hover))
                                                .border_color(rgb(colors.border_accent))
                                        })
                                        .tooltip(simple_tooltip_builder(
                                            "System Monitor (⌘S)",
                                            colors,
                                        ))
                                        .text_xs()
                                        .text_color(rgb(colors.text_muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|shell, _, window, cx| {
                                                cx.stop_propagation();
                                                shell.toggle_system_monitor(window, cx);
                                            }),
                                        )
                                        .child("⌘S"),
                                )
                                .child(
                                    div()
                                        .id("right-drawer-collapse-button")
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .bg(rgb(colors.bg_surface))
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .text_xs()
                                        .text_color(rgb(colors.text_muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|shell, _, window, cx| {
                                                cx.stop_propagation();
                                                shell.toggle_right_drawer(window, cx);
                                            }),
                                        )
                                        .child("⌘B"),
                                ),
                        ),
                )
                .child(body),
        )
}

/// Renders one segment pill (`Tickets` or `Artifacts`) inside the unified right-drawer tab switcher.
fn render_drawer_tab_button(
    id: &'static str,
    tab: RightDrawerTab,
    selected: bool,
    count_badge: Option<usize>,
    indicator_dot_color: Option<u32>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_1p5()
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_window)
        })
        .when(!selected, |el| {
            el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_right_drawer_tab(tab, window, cx);
            }),
        )
        .when_some(indicator_dot_color, |el, dot_color| {
            el.child(
                div()
                    .size(px(DRAWER_TAB_INDICATOR_DOT_PX))
                    .rounded_full()
                    .bg(rgb(dot_color)),
            )
        })
        .child(
            div()
                .text_xs()
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_secondary)
                })
                .child(tab.label()),
        )
        .when_some(count_badge, |el, count| {
            el.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child(format!("{count}")),
            )
        })
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{ThemeColors, ThemePreset};

    use super::SimpleTooltip;
    use crate::theme;

    #[test]
    fn simple_tooltip_preserves_copy_theme_and_max_width_contract() {
        let colors = ThemeColors::from_preset(ThemePreset::Nord);
        let tooltip = SimpleTooltip::new("Switch between Sessions", colors);
        assert_eq!(tooltip.text.as_ref(), "Switch between Sessions");
        assert_eq!(tooltip.colors, colors);
        const {
            assert!(theme::TOOLTIP_MAX_WIDTH_PX == 240.0);
        }
    }
}
