mod addons;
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
mod transcripts;

use gpui::{
    AnyView, App, Context, CursorStyle, FontWeight, MouseButton, Render, SharedString, Window, div,
    prelude::*, px, rgb,
};
use owo_mux_core::{
    CockpitController, ContextUsageLevel, DiscoveredArtifact, RightDrawerTab,
    RightDrawerVisibility, SessionStatus, ThemeColors, show_addons_plus_button,
    visible_right_drawer_tabs,
};

use crate::cockpit_shell::CockpitShell;
use crate::theme;

pub(crate) use addons::{
    AddonsPanelState, render_addon_install_sheet_overlay, render_addons_popover_overlay,
};

pub(crate) use ambient_sliver::{
    AmbientSliverHost, build_ambient_frame_image, render_ambient_sliver,
    render_ambient_style_popover_overlay,
};
#[cfg(any(test, feature = "sim-harness"))]
pub(crate) use artifact_webview::ArtifactPreviewStatus;
pub(crate) use artifact_webview::{
    ArtifactHoverPreviewState, ArtifactListProps, ArtifactPanelHost, ArtifactPreviewKey,
    ArtifactPreviewProps, HoverLeaveOutcome, PREVIEW_HOVER_DEBOUNCE_MS,
    PREVIEW_HOVER_LEAVE_GRACE_MS, compute_artifact_preview_layout, filter_valid_artifacts,
    render_artifact_tab_content,
};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, BuddyCharacterPickerState, BuddyCharacterPickerViewport,
    active_builtin_icon_for_session, apply_buddy_picker_sprite, render_buddy_character_picker,
    resolve_icon_sprite_source, select_buddy_picker_custom_tab, select_buddy_picker_local_pack,
    select_buddy_picker_pack, toggle_buddy_character_picker_with_local_pack,
};
pub(crate) use command_palette::{CommandPaletteState, render_command_palette};
pub(crate) use session_tracker::{SessionTrackerState, render_session_tracker};
#[cfg(test)]
pub(crate) use sidebar::SidebarSpanKind;
pub(crate) use sidebar::{
    DEFAULT_NEW_FOLDER_NAME, SessionDragReorderState, SidebarContextMenuTarget, SidebarDragSource,
    SidebarDropTarget, SidebarItemSpan, drop_slot_to_target_index, render_sidebar_panel,
    resolve_default_spawn_host,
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
pub(crate) use transcripts::{
    SpeakFilterTab, TranscriptsPanelState, render_transcripts_tab_content,
};

/// Diameter in logical pixels of the status indicator dot on right-drawer tab buttons (6 px matches `TICKET_STATUS_DOT_PX` alongside `text_xs` labels).
const DRAWER_TAB_INDICATOR_DOT_PX: f32 = 6.0;
/// Maximum exact numeric badge count shown inside the 32 px collapsed Right Drawer sliver before compacting to `"99+"` (`PROG-051`).
const SLIVER_MAX_EXACT_COUNT: usize = 99;
/// Logical width in pixels of each vertical button inside the 32 px collapsed Right Drawer sliver (`22 px` leaves balanced gutters beside the `5 px` left expand rail).
const RIGHT_DRAWER_SLIVER_BUTTON_WIDTH_PX: f32 = 22.0;
/// Font size in logical pixels for compact count labels inside the 32 px collapsed Right Drawer sliver (`9 px` fits two digits cleanly inside `22 px`).
const RIGHT_DRAWER_SLIVER_COUNT_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact count labels inside the 32 px collapsed Right Drawer sliver (`11 px` gives 2 px vertical breathing room).
const RIGHT_DRAWER_SLIVER_COUNT_LINE_HEIGHT_PX: f32 = 11.0;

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
    /// Currently visible right-drawer tab (`Tickets`, `Artifact`, or opt-in `Transcripts`).
    pub(crate) active_tab: RightDrawerTab,
    /// Tab visibility and quiet `+` add-ons slot policy.
    pub(crate) visibility: RightDrawerVisibility,
    /// True while the quiet `+` Add-ons popover is currently open.
    pub(crate) addons_popover_open: bool,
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
    /// Cached opt-in `OwO Speak` read-only transcripts state.
    pub(crate) transcripts: &'a TranscriptsPanelState,
}

/// Bundled counts and loading flags rendered inside the slim 32 px collapsed Right Drawer sliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RightDrawerSliverProps {
    /// Total count of currently grouped Tickets for the sliver's Tickets button.
    pub(crate) tickets_count: usize,
    /// Number of discovered HTML/renderable artifacts for the active Session.
    pub(crate) artifacts_count: usize,
    /// Number of loaded `OwO Speak` transcripts when the opt-in Transcripts tab is enabled.
    pub(crate) transcripts_count: usize,
    /// True when the opt-in `OwO Speak` `Transcripts` tab is enabled.
    pub(crate) speak_transcripts_enabled: bool,
    /// `true` while GitHub Tickets sync is currently running.
    pub(crate) tickets_syncing: bool,
    /// `true` while a remote artifact preview fetch is in flight.
    pub(crate) artifacts_loading: bool,
    /// `true` while an `OwO Speak` `control.sock` query is in flight.
    pub(crate) transcripts_loading: bool,
}

/// Counts non-degenerate artifacts for the active Session so drawer header badges, sliver counts, and list rendering stay in lockstep (`RULE-027`).
pub(crate) fn valid_artifact_count(items: &[DiscoveredArtifact]) -> usize {
    filter_valid_artifacts(items).len()
}

/// Formats a compact sliver count badge (`None` for `0`, `"1".."99"`, or `"99+"` above `SLIVER_MAX_EXACT_COUNT`) (`RULE-024`, `RULE-027`).
pub(crate) fn format_sliver_badge_count(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > SLIVER_MAX_EXACT_COUNT {
        Some(format!("{SLIVER_MAX_EXACT_COUNT}+"))
    } else {
        Some(format!("{count}"))
    }
}

/// Formats the hover tooltip for one vertical tab launcher button inside the collapsed Right Drawer sliver (`RULE-027`).
pub(crate) fn format_sliver_tab_tooltip(tab: RightDrawerTab, count: usize) -> String {
    let shortcut = match tab {
        RightDrawerTab::Tickets => Some("⌘⇧T"),
        RightDrawerTab::Artifact => Some("⌘⇧A"),
        RightDrawerTab::Transcripts => None,
    };
    match (count > 0, shortcut) {
        (true, Some(keys)) => format!("Open {} · {count} ({keys})", tab.label()),
        (false, Some(keys)) => format!("Open {} ({keys})", tab.label()),
        (true, None) => format!("Open {} · {count}", tab.label()),
        (false, None) => format!("Open {}", tab.label()),
    }
}

/// Returns the hover tooltip for a Right Drawer header tab button, explaining active-tab click-to-collapse (`RULE-027`).
pub(crate) const fn drawer_tab_tooltip(tab: RightDrawerTab, selected: bool) -> &'static str {
    match (tab, selected) {
        (RightDrawerTab::Tickets, true) => "Tickets — click to collapse",
        (RightDrawerTab::Tickets, false) => "Switch to Tickets",
        (RightDrawerTab::Artifact, true) => "Artifacts — click to collapse",
        (RightDrawerTab::Artifact, false) => "Switch to Artifacts",
        (RightDrawerTab::Transcripts, true) => "Dictation — click to collapse",
        (RightDrawerTab::Transcripts, false) => "Switch to OwO Speak Dictation",
    }
}

/// Renders the slim 32 px vertical right-edge sliver shown when the Right Drawer is collapsed,
/// with an interactive left expand edge, aligned `‹` header button, and compact vertical `Tickets` / `Artifacts` buttons.
pub(crate) fn render_right_drawer_sliver(
    props: RightDrawerSliverProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let expand_edge = div()
        .id("right-drawer-sliver-expand-edge")
        .flex_shrink_0()
        .w(px(theme::SIDEBAR_EDGE_RAIL_WIDTH_PX))
        .h_full()
        .cursor_pointer()
        .bg(rgb(colors.bg_panel))
        .border_l_1()
        .border_color(rgb(colors.border_subtle))
        .hover(|style| {
            style
                .border_color(rgb(colors.border_accent))
                .bg(rgb(colors.bg_surface_hover))
        })
        .tooltip(simple_tooltip_builder(
            "Click to expand Right Panel",
            colors,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.toggle_right_drawer(window, cx);
            }),
        );

    let sliver_column = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("right-drawer-sliver-expand-button")
                        .w(px(RIGHT_DRAWER_SLIVER_BUTTON_WIDTH_PX))
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder("Expand Right Panel", colors))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.toggle_right_drawer(window, cx);
                            }),
                        )
                        .child("‹"),
                ),
        )
        .child(
            div()
                .flex_1()
                .w_full()
                .py_2()
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(render_sliver_tab_button(
                    "right-drawer-sliver-tickets",
                    RightDrawerTab::Tickets,
                    "☰",
                    props.tickets_count,
                    props.tickets_syncing.then_some(colors.border_accent),
                    colors,
                    cx,
                ))
                .child(render_sliver_tab_button(
                    "right-drawer-sliver-artifacts",
                    RightDrawerTab::Artifact,
                    "◧",
                    props.artifacts_count,
                    props.artifacts_loading.then_some(colors.border_accent),
                    colors,
                    cx,
                ))
                .when(props.speak_transcripts_enabled, |el| {
                    el.child(render_sliver_tab_button(
                        "right-drawer-sliver-transcripts",
                        RightDrawerTab::Transcripts,
                        "◎",
                        props.transcripts_count,
                        props.transcripts_loading.then_some(colors.border_accent),
                        colors,
                        cx,
                    ))
                }),
        );

    div()
        .id("right-drawer-collapsed-sliver")
        .flex_shrink_0()
        .w(px(theme::RIGHT_DRAWER_SLIVER_WIDTH_PX))
        .h_full()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .bg(rgb(colors.bg_panel))
        .child(expand_edge)
        .child(sliver_column)
}

/// Renders one compact vertical rounded-rectangle tab button inside the 32 px collapsed Right Drawer sliver (`RULE-027`).
fn render_sliver_tab_button(
    id: &'static str,
    tab: RightDrawerTab,
    glyph: &'static str,
    count: usize,
    activity_color: Option<u32>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let badge_text = format_sliver_badge_count(count);
    let tooltip = format_sliver_tab_tooltip(tab, count);

    div()
        .id(id)
        .w(px(RIGHT_DRAWER_SLIVER_BUTTON_WIDTH_PX))
        .py_1p5()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_0p5()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(activity_color.map_or_else(|| rgb(colors.border_subtle), rgb))
        .hover(|style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(colors.border_accent))
        })
        .tooltip(simple_tooltip_builder(tooltip, colors))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_right_drawer_tab(tab, window, cx);
            }),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child(glyph),
        )
        .when_some(badge_text, |el, count_label| {
            el.child(
                div()
                    .text_size(px(RIGHT_DRAWER_SLIVER_COUNT_FONT_PX))
                    .line_height(px(RIGHT_DRAWER_SLIVER_COUNT_LINE_HEIGHT_PX))
                    .text_color(rgb(colors.text_muted))
                    .child(count_label),
            )
        })
}

/// Renders the unified collapsible right-hand drawer with a draggable left-edge resize handle
/// and clean segmented `Tickets | Artifacts` header switcher plus a minimal `›` collapse control.
pub(crate) fn render_right_drawer(
    controller: &CockpitController,
    props: RightDrawerProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let tickets_count = props.tickets.cached_grouped.total_count();
    let active_discovered_count = valid_artifact_count(props.artifact_list.items);
    let transcripts_count = props.transcripts.transcripts.len();
    let tickets_syncing = props.tickets.is_syncing();
    let artifacts_loading = props.artifact_list.loading_status.is_some();
    let transcripts_loading = props.transcripts.loading;
    let visible_tabs = visible_right_drawer_tabs(props.visibility);
    let show_plus = show_addons_plus_button(props.visibility);

    let body = match props.active_tab {
        RightDrawerTab::Tickets => {
            render_tickets_tab_content(controller, props.tickets, props.now_ms, colors, cx)
                .into_any_element()
        }
        RightDrawerTab::Artifact => {
            render_artifact_tab_content(props.artifact_list, colors, cx).into_any_element()
        }
        RightDrawerTab::Transcripts => {
            render_transcripts_tab_content(props.transcripts, colors, cx).into_any_element()
        }
    };

    let mut tab_strip = div()
        .flex()
        .items_center()
        .p_0p5()
        .gap_0p5()
        .rounded_md()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle));

    let compact_tabs = visible_tabs.len() >= 3;
    for &tab in visible_tabs {
        let selected = props.active_tab == tab;
        let (id, count_badge, indicator_dot) = match tab {
            RightDrawerTab::Tickets => (
                "right-drawer-tab-tickets",
                Some(tickets_count),
                tickets_syncing.then_some(colors.border_accent),
            ),
            RightDrawerTab::Artifact => (
                "right-drawer-tab-artifacts",
                Some(active_discovered_count),
                artifacts_loading.then_some(colors.border_accent),
            ),
            RightDrawerTab::Transcripts => (
                "right-drawer-tab-transcripts",
                (transcripts_count > 0).then_some(transcripts_count),
                transcripts_loading.then_some(colors.border_accent),
            ),
        };
        tab_strip = tab_strip.child(render_drawer_tab_button(
            id,
            tab,
            selected,
            compact_tabs,
            count_badge,
            indicator_dot,
            colors,
            cx,
        ));
    }

    if show_plus {
        let plus_active = props.addons_popover_open;
        tab_strip = tab_strip.child(
            div()
                .id("right-drawer-addons-plus")
                .px_1p5()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(if plus_active {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_window)
                })
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .text_color(rgb(colors.text_primary))
                })
                .tooltip(simple_tooltip_builder(
                    "OwO Add-ons & Sibling Feeds",
                    colors,
                ))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if plus_active {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_muted)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.toggle_addons_popover(cx);
                    }),
                )
                .child("+"),
        );
    }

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
                        .child(tab_strip)
                        .child(
                            div()
                                .id("right-drawer-collapse-edge-button")
                                .flex_shrink_0()
                                .px_1p5()
                                .py_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                        .text_color(rgb(colors.text_primary))
                                })
                                .tooltip(simple_tooltip_builder("Collapse Right Panel", colors))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_right_drawer(window, cx);
                                    }),
                                )
                                .child("›"),
                        ),
                )
                .child(body),
        )
}

/// Renders one segment button (`Tickets`, `Artifacts`, or `Dictation`) inside the unified right-drawer tab switcher.
///
/// Clicking an inactive tab opens it; clicking the already-active tab collapses the drawer into its 32 px sliver.
#[allow(clippy::too_many_arguments)]
fn render_drawer_tab_button(
    id: &'static str,
    tab: RightDrawerTab,
    selected: bool,
    compact: bool,
    count_badge: Option<usize>,
    indicator_dot_color: Option<u32>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .when(compact, |el| el.px_1p5())
        .when(!compact, |el| el.px_2())
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_1()
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_window)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .tooltip(simple_tooltip_builder(
            drawer_tab_tooltip(tab, selected),
            colors,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                if selected {
                    shell.toggle_right_drawer(window, cx);
                } else {
                    shell.select_right_drawer_tab(tab, window, cx);
                }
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
    use owo_mux_core::{
        DiscoveredArtifact, DiscoveredArtifactKind, DiscoveredArtifactSource,
        DiscoveredArtifactTarget, HostId, RightDrawerTab, SessionId, ThemeColors, ThemePreset,
    };

    use super::{
        SimpleTooltip, drawer_tab_tooltip, filter_valid_artifacts, format_sliver_badge_count,
        format_sliver_tab_tooltip, valid_artifact_count,
    };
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

    #[test]
    fn right_drawer_sliver_helpers_format_counts_and_tooltips_cleanly() {
        assert_eq!(format_sliver_badge_count(0), None);
        assert_eq!(format_sliver_badge_count(1).as_deref(), Some("1"));
        assert_eq!(format_sliver_badge_count(99).as_deref(), Some("99"));
        assert_eq!(format_sliver_badge_count(100).as_deref(), Some("99+"));

        assert_eq!(
            format_sliver_tab_tooltip(RightDrawerTab::Tickets, 0),
            "Open Tickets (⌘⇧T)"
        );
        assert_eq!(
            format_sliver_tab_tooltip(RightDrawerTab::Tickets, 4),
            "Open Tickets · 4 (⌘⇧T)"
        );
        assert_eq!(
            format_sliver_tab_tooltip(RightDrawerTab::Artifact, 0),
            "Open Artifacts (⌘⇧A)"
        );
        assert_eq!(
            format_sliver_tab_tooltip(RightDrawerTab::Artifact, 2),
            "Open Artifacts · 2 (⌘⇧A)"
        );

        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Tickets, true),
            "Tickets — click to collapse"
        );
        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Tickets, false),
            "Switch to Tickets"
        );
        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Artifact, true),
            "Artifacts — click to collapse"
        );
        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Artifact, false),
            "Switch to Artifacts"
        );
        assert_eq!(
            format_sliver_tab_tooltip(RightDrawerTab::Transcripts, 3),
            "Open Dictation · 3"
        );
        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Transcripts, true),
            "Dictation — click to collapse"
        );
        assert_eq!(
            drawer_tab_tooltip(RightDrawerTab::Transcripts, false),
            "Switch to OwO Speak Dictation"
        );
    }

    #[test]
    fn valid_artifact_count_filters_degenerate_entries_and_matches_zero_empty_state() {
        let make_artifact = |title: &str, seq: u64| DiscoveredArtifact {
            dedup_key: format!("file:/workspace/report-{seq}.html"),
            session_id: SessionId::new(1),
            host_id: HostId::new("local"),
            is_remote_file: false,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            title: title.to_string(),
            target: DiscoveredArtifactTarget::FilePath(format!("/workspace/report-{seq}.html")),
            last_seen_seq: seq,
        };

        assert_eq!(valid_artifact_count(&[]), 0);

        let degenerate_only = vec![
            make_artifact("", 1),
            make_artifact("   ", 2),
            make_artifact("...", 3),
        ];
        assert_eq!(valid_artifact_count(&degenerate_only), 0);
        assert_eq!(
            valid_artifact_count(&degenerate_only),
            filter_valid_artifacts(&degenerate_only).len()
        );
        assert_eq!(
            format_sliver_badge_count(valid_artifact_count(&degenerate_only)),
            None
        );

        let mixed = vec![
            make_artifact("   ", 4),
            make_artifact("Latency Audit", 5),
            make_artifact("..", 6),
        ];
        assert_eq!(valid_artifact_count(&mixed), 1);
        assert_eq!(
            valid_artifact_count(&mixed),
            filter_valid_artifacts(&mixed).len()
        );
    }
}
