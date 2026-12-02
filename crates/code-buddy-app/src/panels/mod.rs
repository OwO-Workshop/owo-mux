mod ambient_sliver;
mod artifact_webview;
mod buddies_sliver;
mod command_palette;
mod sidebar;
mod tickets;

use code_buddy_core::{
    CockpitController, ContextUsageLevel, PanelSlot, RightDrawerTab, SessionStatus, ThemeColors,
    WebViewBounds,
};
use gpui::{
    AnyView, App, Context, CursorStyle, FontWeight, MouseButton, Render, SharedString, Window, div,
    prelude::*, px, rgb,
};
use wry::Rect;
use wry::dpi::{LogicalPosition, LogicalSize};

use crate::cockpit_shell::CockpitShell;
use crate::theme;

pub(crate) use ambient_sliver::{AmbientFooterProps, AmbientSliverHost, render_ambient_sliver};
pub(crate) use artifact_webview::{
    ArtifactInputAction, ArtifactInputState, ArtifactListProps, ArtifactListScope,
    ArtifactListViewState, ArtifactPanelHost, render_artifact_tab_content,
};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, BuddyCharacterPickerState, BuddyCharacterPickerViewport,
    KeepAlivePanelProps, active_builtin_icon_for_session, apply_buddy_picker_sprite,
    render_buddy_character_picker, render_keep_alive_popover, resolve_icon_sprite_source,
    select_buddy_picker_pack, toggle_buddy_character_picker,
};
pub(crate) use command_palette::{CommandPaletteState, render_command_palette};
pub(crate) use sidebar::render_sidebar_panel;
pub(crate) use tickets::{
    TicketDetailModalState, TicketsPanelState, ZoomModalState, ZoomModalViewport,
    render_ticket_detail_modal, render_tickets_kanban_modal, render_tickets_tab_content,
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

/// Converts validated logical `WebViewBounds` into a `wry::Rect` shared by docked `WKWebView` hosts (`RULE-027`).
pub(super) fn to_wry_rect(bounds: WebViewBounds) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.x), f64::from(bounds.y)).into(),
        size: LogicalSize::new(f64::from(bounds.width), f64::from(bounds.height)).into(),
    }
}

/// Pure view projection for the slim top-left restore chip shown while the Left Sessions Sidebar is minimized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidebarRestoreChipState {
    /// Number of background Sessions currently flagged with unread `NeedsAttention`.
    pub(crate) unread_attention_count: usize,
}

impl SidebarRestoreChipState {
    /// Projects restore-chip state from `controller`, returning `None` while the Left Sidebar is visible.
    pub(crate) fn from_controller(controller: &CockpitController) -> Option<Self> {
        if controller.is_panel_visible(PanelSlot::Sidebar) {
            return None;
        }
        Some(Self {
            unread_attention_count: controller.unread_attention_count(),
        })
    }

    /// Returns whether the minimized restore chip should display an unread attention count badge.
    pub(crate) const fn has_attention_badge(self) -> bool {
        self.unread_attention_count > 0
    }
}

/// Renders the slim floating top-left restore chip (`»` + optional `NeedsAttention` badge) when the Sessions Sidebar is hidden.
pub(crate) fn render_sidebar_restore_chip(
    state: SidebarRestoreChipState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let has_attention = state.has_attention_badge();
    div()
        .id("sidebar-restore-chip")
        .occlude()
        .absolute()
        .top_2()
        .left_2()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(if has_attention {
            rgb(colors.status_attention)
        } else {
            rgb(colors.border_subtle)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .tooltip(simple_tooltip_builder("Show Sidebar (⌘\\)", colors))
        .shadow_md()
        .flex()
        .items_center()
        .gap_1p5()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.toggle_sidebar_panel(window, cx);
            }),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_primary))
                .child("»"),
        )
        .when(has_attention, |el| {
            el.child(
                div()
                    .id("sidebar-restore-attention-badge")
                    .px_1p5()
                    .py_0p5()
                    .rounded_full()
                    .bg(rgb(colors.status_attention))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(colors.bg_window))
                    .child(format!("{}", state.unread_attention_count)),
            )
        })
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
    /// Native `WKWebView` Artifact host state.
    pub(crate) artifact_host: &'a ArtifactPanelHost,
    /// Inline URL / local path input state for the Artifacts tab.
    pub(crate) artifact_input: &'a ArtifactInputState,
    /// Discovered chat artifacts and filter/tray state for the Artifacts tab and tab pill badge.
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
    let active_discovered_count = props.artifact_list.this_session.len();
    let tickets_syncing = props.tickets.is_syncing();
    let has_active_artifact = props.artifact_host.active_artifact().is_some();
    let tickets_active = props.active_tab == RightDrawerTab::Tickets;
    let artifacts_active = props.active_tab == RightDrawerTab::Artifact;

    let body = match props.active_tab {
        RightDrawerTab::Tickets => {
            render_tickets_tab_content(controller, props.tickets, props.now_ms, colors, cx)
                .into_any_element()
        }
        RightDrawerTab::Artifact => render_artifact_tab_content(
            props.artifact_host,
            props.artifact_input,
            props.artifact_list,
            colors,
            cx,
        )
        .into_any_element(),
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
                                    has_active_artifact.then_some(colors.status_running),
                                    colors,
                                    cx,
                                )),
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
    use code_buddy_core::{ThemeColors, ThemePreset};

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
