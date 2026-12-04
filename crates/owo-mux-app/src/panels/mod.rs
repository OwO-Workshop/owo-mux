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
    CockpitController, ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId,
    ContextPluginStatusDot, ContextPluginTile, ContextUsageLevel, DiscoveredArtifact,
    RightDrawerTab, RightDrawerVisibility, SessionStatus, ThemeColors, build_context_plugin_tiles,
    context_tile_grid_columns, context_tile_row_ranges, show_addons_plus_button,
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

/// Diameter in logical pixels of the status indicator dot on Context Drawer plugin tiles (6 px matches `TICKET_STATUS_DOT_PX` alongside `text_xs` labels).
const DRAWER_TAB_INDICATOR_DOT_PX: f32 = 6.0;
/// Font size in logical pixels for the uppercase `"CONTEXT"` micro-label and plugin tile subtitles.
const CONTEXT_MICRO_LABEL_FONT_PX: f32 = 10.5;
/// Maximum exact numeric badge count shown inside the 32 px collapsed Context Drawer sliver before compacting to `"99+"` (`PROG-051`).
const SLIVER_MAX_EXACT_COUNT: usize = 99;
/// Logical width in pixels of each vertical button inside the 32 px collapsed Context Drawer sliver (`22 px` leaves balanced gutters beside the `5 px` left expand rail).
const RIGHT_DRAWER_SLIVER_BUTTON_WIDTH_PX: f32 = 22.0;
/// Font size in logical pixels for compact count labels inside the 32 px collapsed Context Drawer sliver (`9 px` fits two digits cleanly inside `22 px`).
const RIGHT_DRAWER_SLIVER_COUNT_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact count labels inside the 32 px collapsed Context Drawer sliver (`11 px` gives 2 px vertical breathing room).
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

/// Bundled state passed into `render_right_drawer` for the collapsible Context Drawer.
pub(crate) struct RightDrawerProps<'a> {
    /// Currently active Context Drawer plugin (`Tickets`, `Artifacts`, `Dictation`, or `Wasm`).
    pub(crate) active_plugin: ContextPluginId,
    /// Tab visibility and `+ Plugins` add-ons slot policy.
    pub(crate) visibility: RightDrawerVisibility,
    /// True while the `+ Plugins` Add-ons popover is currently open.
    pub(crate) addons_popover_open: bool,
    /// Clamped logical drawer width.
    pub(crate) width_px: f32,
    /// Whether the user is actively dragging the left-edge resize divider.
    pub(crate) is_resizing: bool,
    /// Tickets panel caches, filter, and dispatch launcher state.
    pub(crate) tickets: &'a TicketsPanelState,
    /// Optional active repository short label displayed under the Tickets plugin tile.
    pub(crate) tickets_subtitle: Option<&'a str>,
    /// Current monotonic millisecond clock reading for relative sync age and spinner framing.
    pub(crate) now_ms: u64,
    /// Active-Session discovered HTML artifacts and inline loading/error banners for the Artifacts panel.
    pub(crate) artifact_list: ArtifactListProps<'a>,
    /// Cached `OwO Speak` read-only transcripts state.
    pub(crate) transcripts: &'a TranscriptsPanelState,
    /// Registered custom Rust -> WASM plugin panels rendered as tiles in the Context Drawer grid.
    pub(crate) wasm_plugins: &'a [ContextDrawerWasmPluginSummary],
}

/// Bundled counts, loading flags, and WASM plugins rendered inside the slim 32 px collapsed Context Drawer sliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RightDrawerSliverProps<'a> {
    /// Total count of currently grouped Tickets for the sliver's Tickets launcher.
    pub(crate) tickets_count: usize,
    /// Number of discovered HTML/renderable artifacts for the active Session.
    pub(crate) artifacts_count: usize,
    /// Number of loaded `OwO Speak` transcripts when the Dictation plugin is enabled.
    pub(crate) transcripts_count: usize,
    /// True when the `OwO Speak` Dictation plugin is enabled.
    pub(crate) speak_transcripts_enabled: bool,
    /// `true` while GitHub Tickets sync is currently running.
    pub(crate) tickets_syncing: bool,
    /// `true` while a remote artifact preview fetch is in flight.
    pub(crate) artifacts_loading: bool,
    /// `true` while an `OwO Speak` `control.sock` query is in flight.
    pub(crate) transcripts_loading: bool,
    /// Registered custom Rust -> WASM plugin panels offered as sliver launchers.
    pub(crate) wasm_plugins: &'a [ContextDrawerWasmPluginSummary],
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

/// Formats the hover tooltip for one registered WASM plugin launcher inside the collapsed Context Drawer sliver.
pub(crate) fn format_sliver_wasm_tooltip(title: &str, id: &str) -> String {
    let label = match title.trim() {
        "" => id,
        trimmed => trimmed,
    };
    format!("Open {label} · WASM plugin")
}

/// Maps a `ContextPluginStatusDot` to its corresponding theme RGB color.
const fn plugin_status_dot_color(dot: ContextPluginStatusDot, colors: ThemeColors) -> u32 {
    match dot {
        ContextPluginStatusDot::Active => colors.status_running,
        ContextPluginStatusDot::Syncing => colors.border_accent,
        ContextPluginStatusDot::Offline => colors.status_stopped,
        ContextPluginStatusDot::Error => colors.status_error,
    }
}

/// Renders the slim 32 px vertical right-edge sliver shown when the Context Drawer is collapsed,
/// with an interactive left expand edge, aligned `‹` header button, and compact vertical plugin launchers.
pub(crate) fn render_right_drawer_sliver(
    props: RightDrawerSliverProps<'_>,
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
            "Click to expand Context Drawer",
            colors,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.toggle_right_drawer(window, cx);
            }),
        );

    let mut launchers = div()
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
        });

    for wasm_plugin in props.wasm_plugins {
        launchers = launchers.child(render_sliver_wasm_button(wasm_plugin, colors, cx));
    }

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
                        .tooltip(simple_tooltip_builder("Expand Context Drawer", colors))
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
        .child(launchers);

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

/// Renders one compact vertical rounded-rectangle launcher button for a registered WASM plugin in the 32 px sliver.
fn render_sliver_wasm_button(
    plugin: &ContextDrawerWasmPluginSummary,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let plugin_id = plugin.id.clone();
    let element_id = SharedString::from(format!("right-drawer-sliver-wasm-{}", plugin.id));
    let tooltip = format_sliver_wasm_tooltip(&plugin.title, &plugin.id);

    div()
        .id(element_id)
        .w(px(RIGHT_DRAWER_SLIVER_BUTTON_WIDTH_PX))
        .py_1p5()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.border_subtle))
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
                shell.select_context_plugin(ContextPluginId::Wasm(plugin_id.clone()), window, cx);
            }),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child("◈"),
        )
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

/// Renders the collapsible Context Drawer with a draggable left-edge resize handle,
/// a crisp Context header, a pinned responsive Plugin Tile Grid, and the active plugin's panel body underneath.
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
    let tickets_has_error =
        props.tickets.status_error.is_some() || props.tickets.config_error.is_some();
    let artifacts_loading = props.artifact_list.loading_status.is_some();
    let transcripts_loading = props.transcripts.loading;
    let dictation_connected = props.transcripts.status.is_some();
    let dictation_has_error = props.transcripts.security_error.is_some();
    let show_plus = show_addons_plus_button(props.visibility);

    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &props.active_plugin,
        visibility: props.visibility,
        tickets_count,
        tickets_syncing,
        tickets_has_error,
        tickets_subtitle: props.tickets_subtitle,
        artifacts_count: active_discovered_count,
        artifacts_loading,
        dictation_count: transcripts_count,
        dictation_connected,
        dictation_loading: transcripts_loading,
        dictation_has_error,
        wasm_plugins: props.wasm_plugins,
    });

    let active_plugin_title = tiles
        .iter()
        .find(|tile| tile.selected)
        .map(|tile| tile.title.clone())
        .unwrap_or_else(|| match &props.active_plugin {
            ContextPluginId::Tickets => "Tickets".to_string(),
            ContextPluginId::Artifacts => "Artifacts".to_string(),
            ContextPluginId::Dictation => "Dictation".to_string(),
            ContextPluginId::Wasm(id) => id.clone(),
        });

    let total_slots = tiles.len() + usize::from(show_plus);
    let cols = context_tile_grid_columns(total_slots, props.width_px);
    let compact_tile_padding = cols >= 3;
    let row_ranges = context_tile_row_ranges(total_slots, cols);

    let mut tile_grid = div()
        .id("context-drawer-plugin-tile-grid")
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .when(compact_tile_padding, |el| el.px_2())
        .when(!compact_tile_padding, |el| el.px_2p5())
        .py_2()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .gap_1p5();

    for range in row_ranges {
        let mut row = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .when(compact_tile_padding, |el| el.gap_1())
            .when(!compact_tile_padding, |el| el.gap_1p5());
        let slot_count = range.len();
        for slot_index in range {
            if let Some(tile) = tiles.get(slot_index) {
                row = row.child(render_context_plugin_tile(
                    tile,
                    compact_tile_padding,
                    colors,
                    cx,
                ));
            } else {
                row = row.child(render_addons_plus_tile(
                    props.addons_popover_open,
                    compact_tile_padding,
                    colors,
                    cx,
                ));
            }
        }
        for _ in slot_count..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        tile_grid = tile_grid.child(row);
    }

    let body = match &props.active_plugin {
        ContextPluginId::Tickets => {
            render_tickets_tab_content(controller, props.tickets, props.now_ms, colors, cx)
                .into_any_element()
        }
        ContextPluginId::Artifacts => {
            render_artifact_tab_content(props.artifact_list, colors, cx).into_any_element()
        }
        ContextPluginId::Dictation => {
            render_transcripts_tab_content(props.transcripts, colors, cx).into_any_element()
        }
        ContextPluginId::Wasm(panel_id) => {
            render_wasm_plugin_context_panel(panel_id, props.wasm_plugins, colors)
                .into_any_element()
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
                        .w_full()
                        .min_w_0()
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
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(CONTEXT_MICRO_LABEL_FONT_PX))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_muted))
                                        .child("CONTEXT"),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(rgb(colors.text_muted))
                                        .child("·"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(active_plugin_title),
                                ),
                        )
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
                                .tooltip(simple_tooltip_builder("Collapse Context Drawer", colors))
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
                .child(tile_grid)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(body),
                ),
        )
}

/// Returns the stable GPUI element id for a Context Drawer plugin tile.
fn context_plugin_tile_element_id(id: &ContextPluginId) -> SharedString {
    match id {
        ContextPluginId::Tickets => SharedString::from("right-drawer-tab-tickets"),
        ContextPluginId::Artifacts => SharedString::from("right-drawer-tab-artifacts"),
        ContextPluginId::Dictation => SharedString::from("right-drawer-tab-transcripts"),
        ContextPluginId::Wasm(slug) => SharedString::from(format!("right-drawer-plugin-wasm-{slug}")),
    }
}

/// Renders one uniform rounded-rectangle plugin tile card inside the pinned Context Drawer grid.
fn render_context_plugin_tile(
    tile: &ContextPluginTile,
    compact_padding: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let element_id = context_plugin_tile_element_id(&tile.id);
    let plugin_id = tile.id.clone();
    let selected = tile.selected;
    let dot_color = tile
        .status_dot
        .map(|dot| plugin_status_dot_color(dot, colors));

    div()
        .id(element_id)
        .flex_1()
        .min_w_0()
        .when(compact_padding, |el| el.px_1p5())
        .when(!compact_padding, |el| el.px_2())
        .py_1p5()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap_0p5()
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_surface)
        })
        .border_color(if selected {
            rgb(colors.accent_primary)
        } else {
            rgb(colors.border_subtle)
        })
        .hover(|style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(colors.border_accent))
        })
        .tooltip(simple_tooltip_builder(tile.tooltip.clone(), colors))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_context_plugin(plugin_id.clone(), window, cx);
            }),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when_some(dot_color, |el, color| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(DRAWER_TAB_INDICATOR_DOT_PX))
                                    .rounded_full()
                                    .bg(rgb(color)),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(if selected {
                                    rgb(colors.accent_primary)
                                } else {
                                    rgb(colors.text_muted)
                                })
                                .child(tile.glyph),
                        )
                        .child(
                            div()
                                .min_w_0()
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
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(tile.title.clone()),
                        ),
                )
                .when_some(tile.count, |el, count| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if selected {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .child(format!("{count}")),
                    )
                }),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(CONTEXT_MICRO_LABEL_FONT_PX))
                .text_color(rgb(colors.text_muted))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(tile.subtitle.clone()),
        )
}

/// Renders the matching `+ Plugins` tile card inside the Context Drawer grid to open the Add-ons popover.
fn render_addons_plus_tile(
    popover_open: bool,
    compact_padding: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id("right-drawer-addons-plus")
        .flex_1()
        .min_w_0()
        .when(compact_padding, |el| el.px_1p5())
        .when(!compact_padding, |el| el.px_2())
        .py_1p5()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap_0p5()
        .bg(if popover_open {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_surface)
        })
        .border_color(if popover_open {
            rgb(colors.accent_primary)
        } else {
            rgb(colors.border_subtle)
        })
        .hover(|style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(colors.border_accent))
        })
        .tooltip(simple_tooltip_builder(
            "Context Plugins & OwO Add-ons",
            colors,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, _window, cx| {
                cx.stop_propagation();
                shell.toggle_addons_popover(cx);
            }),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if popover_open {
                            rgb(colors.accent_primary)
                        } else {
                            rgb(colors.text_muted)
                        })
                        .child("+"),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .font_weight(if popover_open {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if popover_open {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child("Plugins"),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(CONTEXT_MICRO_LABEL_FONT_PX))
                .text_color(rgb(colors.text_muted))
                .overflow_hidden()
                .whitespace_nowrap()
                .child("Add-ons"),
        )
}

/// Renders the read-only host card for an active registered Rust -> WASM plugin inside the Context Drawer body.
fn render_wasm_plugin_context_panel(
    panel_id: &str,
    wasm_plugins: &[ContextDrawerWasmPluginSummary],
    colors: ThemeColors,
) -> impl IntoElement {
    let summary = wasm_plugins.iter().find(|plugin| plugin.id == panel_id);
    let title = summary
        .map(|plugin| {
            let trimmed = plugin.title.trim();
            if trimmed.is_empty() {
                plugin.id.as_str()
            } else {
                trimmed
            }
        })
        .unwrap_or(panel_id)
        .to_string();
    let revision = summary.map_or(1, |plugin| plugin.revision);
    let status_label = if summary.is_some() {
        "Active · Read-only host"
    } else {
        "Not registered"
    };

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(rgb(colors.accent_primary))
                                        .child("◈"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .text_size(px(CONTEXT_MICRO_LABEL_FONT_PX))
                                .text_color(rgb(colors.status_running))
                                .child(format!("rev {revision}")),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(format!("Plugin ID: {panel_id}")),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(status_label),
                ),
        )
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        ContextPluginId, DiscoveredArtifact, DiscoveredArtifactKind, DiscoveredArtifactSource,
        DiscoveredArtifactTarget, HostId, RightDrawerTab, SessionId, ThemeColors, ThemePreset,
    };

    use super::{
        SimpleTooltip, context_plugin_tile_element_id, filter_valid_artifacts,
        format_sliver_badge_count, format_sliver_tab_tooltip, format_sliver_wasm_tooltip,
        valid_artifact_count,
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
            format_sliver_tab_tooltip(RightDrawerTab::Transcripts, 3),
            "Open Dictation · 3"
        );
        assert_eq!(
            format_sliver_wasm_tooltip("Perf HUD", "perf-hud"),
            "Open Perf HUD · WASM plugin"
        );
        assert_eq!(
            format_sliver_wasm_tooltip("   ", "trace-map"),
            "Open trace-map · WASM plugin"
        );

        assert_eq!(
            context_plugin_tile_element_id(&ContextPluginId::Tickets).as_ref(),
            "right-drawer-tab-tickets"
        );
        assert_eq!(
            context_plugin_tile_element_id(&ContextPluginId::Artifacts).as_ref(),
            "right-drawer-tab-artifacts"
        );
        assert_eq!(
            context_plugin_tile_element_id(&ContextPluginId::Dictation).as_ref(),
            "right-drawer-tab-transcripts"
        );
        assert_eq!(
            context_plugin_tile_element_id(&ContextPluginId::Wasm("perf-hud".into())).as_ref(),
            "right-drawer-plugin-wasm-perf-hud"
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
