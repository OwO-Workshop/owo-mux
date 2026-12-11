mod addons;
mod ambient_sliver;
mod ambient_vector;
mod artifact_webview;
mod buddies_sliver;
mod buddy_vector;
mod center_webview;
mod command_palette;
mod debug_hud;
mod helper;
mod sidebar;
mod status_bar;
mod system_monitor;
mod terminal_pane;
mod tickets;
mod toast_overlay;
mod transcripts;
mod vector_icons;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use gpui::{
    AnyView, App, Context, CursorStyle, Div, FontWeight, Image, ImageFormat, ImageSource,
    MouseButton, ObjectFit, Render, SharedString, Stateful, Window, div, img, prelude::*, px, rgb,
};
use owo_mux_core::{
    CockpitController, ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId,
    ContextPluginTile, ContextUsageLevel, OwOAddonId, Session, SessionId, SessionStatus,
    ThemeColors, build_context_plugin_tiles, context_tile_grid_columns, context_tile_row_ranges,
};

use crate::cockpit_shell::CockpitShell;
use crate::theme;

pub(crate) use addons::{
    AddonLifecycleState, render_speak_install_card, sanitize_lifecycle_error_output,
};
pub(crate) use helper::{
    CoupledBrowserDriverProps, HelperPanelProps, render_coupled_driver_top_card,
    render_helper_context_panel, right_column_card_border_rgba,
};

pub(crate) use ambient_sliver::{AmbientSliverHost, render_ambient_sliver};
#[cfg(any(test, feature = "sim-harness"))]
pub(crate) use artifact_webview::ArtifactPreviewStatus;
pub(crate) use artifact_webview::{
    ArtifactHoverPreviewState, ArtifactListProps, ArtifactPanelHost, ArtifactPreviewKey,
    ArtifactPreviewProps, HoverLeaveOutcome, PREVIEW_HOVER_DEBOUNCE_MS,
    PREVIEW_HOVER_LEAVE_GRACE_MS, artifact_row_subtitle, compute_artifact_preview_layout,
    filter_valid_artifacts, render_artifact_tab_content, uses_link_card_preview,
};
pub(crate) use buddies_sliver::BuddiesSliverState;
pub(crate) use center_webview::{
    CenterStagePopOutAction, CenterStageWebViewHost, render_center_stage_webview_panel,
    resolve_center_stage_pop_out_action, spawn_owo_ui_in_external_browser,
};
pub(crate) use command_palette::{CommandPaletteState, render_command_palette};
pub(crate) use debug_hud::{render_debug_hud_left_overlay, render_debug_hud_right_overlay};
#[cfg(test)]
pub(crate) use sidebar::SidebarSpanKind;
pub(crate) use sidebar::{
    DEFAULT_NEW_FOLDER_NAME, FOLDER_DRAG_AUTO_EXPAND_DURATION, SessionDragReorderState,
    SidebarContextMenuTarget, SidebarDragSource, SidebarDropTarget, SidebarItemSpan,
    count_sidebar_sessions, drop_slot_to_target_index, render_sidebar_panel,
    resolve_default_spawn_host,
};
pub(crate) use status_bar::{
    STATUS_BAR_HEIGHT_PX, format_status_bar_context_path, read_local_git_branch, render_status_bar,
};
pub(crate) use system_monitor::SystemMonitorState;
#[cfg(test)]
pub(crate) use terminal_pane::{
    DRAG_AUTOSCROLL_INTERVAL, TerminalScrollController, viewport_moved_without_wheel,
};
pub(crate) use terminal_pane::{
    DragAutoscroll, DragAutoscrollTick, TerminalPane, TerminalPaneRenderProps, TerminalPaneRole,
    drag_autoscroll_tick,
};
pub(crate) use tickets::{
    RunbookPopoverViewport, TicketsPanelState, detect_installed_agents,
    project_panel_tickets_status_bar, render_runbook_step_popover, render_tickets_tab_content,
};
pub(crate) use toast_overlay::{
    MacOsBellPlayer, detect_completed_tickets, error_should_offer_configure_hosts,
    render_toast_overlay,
};
pub(crate) use transcripts::{
    SpeakFilterTab, TranscriptsPanelState, render_transcripts_tab_content,
};
pub(crate) use vector_icons::{
    render_close_icon, render_document_page_vector_icon, render_helper_terminal_sparkle_icon,
    render_link_icon, render_microphone_icon, render_pop_out_icon, render_refresh_icon,
    render_session_app_icon, render_session_browser_icon, render_session_remote_icon,
    render_session_terminal_icon, render_sessions_icon, render_ticket_stub_icon,
};

/// Fixed height in logical pixels of each icon-only Context Drawer plugin tile (`30px` in Row 1 Col 3 4-up grid).
const CONTEXT_TILE_HEIGHT_PX: f32 = 30.0;
/// Width and height in logical pixels of the custom GPUI vector icon box inside each Context Drawer tile.
const CONTEXT_TILE_ICON_SIZE_PX: f32 = 15.0;
/// Font size in logical pixels for micro-labels such as the WASM plugin revision badge.
const CONTEXT_MICRO_LABEL_FONT_PX: f32 = 10.5;
/// Alpha byte (`0.14 * 255`) for active role-tinted Context Drawer tiles (matches `--purple-soft`).
const ROLE_TINT_SOFT_ALPHA: u8 = 0x24;
/// Alpha byte (`0.44 * 255`) for active role-tinted Context Drawer tiles and Row 2 Col 3 body card borders (matches `--purple-border`).
const ROLE_TINT_BORDER_ALPHA: u8 = 0x70;
/// Blue role accent RGB for Tickets on dark themes (`#60A5FA`).
const TICKETS_ROLE_ACCENT_DARK: u32 = 0x60A5FA;
/// Blue role accent RGB for Tickets on light themes (`#2563EB`).
const TICKETS_ROLE_ACCENT_LIGHT: u32 = 0x2563EB;
/// Pink/Rose role accent RGB for Artifacts on dark themes (`#F472B6`).
const ARTIFACTS_ROLE_ACCENT_DARK: u32 = 0xF472B6;
/// Pink/Rose role accent RGB for Artifacts on light themes (`#DB2777`).
const ARTIFACTS_ROLE_ACCENT_LIGHT: u32 = 0xDB2777;
/// Canonical OwO Mux product icon embedded from `.owo-spec/assets/product-icons/png/owo-mux.png`
/// (1024×1024 Retina rasterization of `.owo-spec/assets/product-icons/svg/owo-mux.svg`).
/// shortcut: GPUI 0.2.2 `ImageFormat::Svg` skips RGBA→BGRA swizzle on macOS Metal (`platform.rs:1779`),
/// rendering purple `#7C5CFF` as pink; switch back to `owo-mux.svg` directly once GPUI fixes SVG swizzling.
const PRODUCT_LOGO_PNG_BYTES: &[u8] =
    include_bytes!("../../../../.owo-spec/assets/product-icons/png/owo-mux.png");
/// Logical width and height in pixels of the framed OwO Mux product emblem inside the Row 1 Col 1 Brand Card (`24×24px`).
pub(super) const PRODUCT_LOGO_SIZE_PX: f32 = 24.0;

static PRODUCT_LOGO_IMAGE: OnceLock<Arc<Image>> = OnceLock::new();

/// Caches the canonical synced OwO Mux product icon as a GPUI `Image`.
fn cached_product_logo_image() -> Arc<Image> {
    Arc::clone(PRODUCT_LOGO_IMAGE.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            PRODUCT_LOGO_PNG_BYTES.to_vec(),
        ))
    }))
}

/// Renders the crisp `#owo-mux-product-logo` `24×24px` canonical Page 17.1 OwO Mux squircle emblem for the Row 1 Col 1 Brand Card.
pub(super) fn render_product_logo_badge(_colors: ThemeColors) -> Stateful<Div> {
    div()
        .id("owo-mux-product-logo")
        .flex_shrink_0()
        .w(px(PRODUCT_LOGO_SIZE_PX))
        .h(px(PRODUCT_LOGO_SIZE_PX))
        .rounded(px(6.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(
            img(ImageSource::Image(cached_product_logo_image()))
                .size_full()
                .object_fit(ObjectFit::Contain),
        )
}

/// Vertical upward shift in logical pixels applied to Center Stage WebView header tooltips so they
/// paint inside GPUI's Row 1 chrome strictly above the native child `WKWebView` top edge (`#783`).
pub(crate) const CENTER_WEBVIEW_HEADER_TOOLTIP_UPWARD_OFFSET_PX: f32 = 44.0;

/// Placement direction for [`SimpleTooltip`] relative to the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TooltipPlacement {
    /// Standard GPUI placement below the cursor.
    BelowCursor,
    /// Shifted above the cursor so the bubble stays in GPUI chrome above a native `WKWebView` (`#783`).
    AboveCursor,
}

/// Computes the painted `(top_y, bottom_y)` in window coordinates for an [`TooltipPlacement::AboveCursor`]
/// tooltip given GPUI's `mouse_position.y` and the laid-out bubble height.
#[cfg(test)]
pub(crate) fn upward_tooltip_vertical_bounds(
    cursor_y_px: f32,
    bubble_height_px: f32,
) -> (f32, f32) {
    let origin_y = cursor_y_px + 1.0;
    let top_y = origin_y - CENTER_WEBVIEW_HEADER_TOOLTIP_UPWARD_OFFSET_PX;
    (top_y, top_y + bubble_height_px)
}

/// Reusable theme-aware GPUI hover tooltip view shared across Sidebar, Buddy picker, and upcoming rail/palette controls (`RULE-027`).
///
/// Wraps the tooltip bubble in bottom padding (`pb_1`) for breathing space above pointers near the bottom window edge.
/// Every element attaching `.tooltip(...)` MUST also declare `.hover(...)` so GPUI 0.2.2 refreshes and dismisses tooltips on mouse-leave under 0 Hz idle.
pub(crate) struct SimpleTooltip {
    /// Human-readable tooltip copy rendered inside the themed bubble.
    text: SharedString,
    /// Active cockpit theme colors captured when the tooltip view is constructed.
    colors: ThemeColors,
    /// Vertical placement relative to the cursor (`BelowCursor` default, `AboveCursor` above native `WKWebView`).
    placement: TooltipPlacement,
}

impl SimpleTooltip {
    /// Constructs a theme-aware tooltip view for `text` rendered below the cursor.
    pub(crate) fn new(text: impl Into<SharedString>, colors: ThemeColors) -> Self {
        Self {
            text: text.into(),
            colors,
            placement: TooltipPlacement::BelowCursor,
        }
    }

    /// Constructs a theme-aware tooltip view for `text` shifted above the cursor so it never crosses
    /// downward into a native `WKWebView` viewport (`#783`).
    pub(crate) fn above_cursor(text: impl Into<SharedString>, colors: ThemeColors) -> Self {
        Self {
            text: text.into(),
            colors,
            placement: TooltipPlacement::AboveCursor,
        }
    }
}

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let bubble = div()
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
            .child(self.text.clone());
        let bubble = match self.placement {
            TooltipPlacement::BelowCursor => bubble,
            TooltipPlacement::AboveCursor => bubble
                .relative()
                .top(px(-CENTER_WEBVIEW_HEADER_TOOLTIP_UPWARD_OFFSET_PX)),
        };
        div().pb_1().child(bubble)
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

/// Builds a GPUI `.tooltip(...)` closure producing an upward-shifted `SimpleTooltip` view (`#783`).
///
/// Preserves the normal-flow root bounds for GPUI's right-edge horizontal clamping while painting
/// the tooltip bubble strictly above the cursor so native child `WKWebView` views cannot clip it.
/// Callers MUST pair with `.hover(...)` so GPUI 0.2.2 dismisses the tooltip on mouse-leave.
pub(crate) fn simple_upward_tooltip_builder(
    text: impl Into<SharedString>,
    colors: ThemeColors,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| {
        let label = text.clone();
        cx.new(|_cx| SimpleTooltip::above_cursor(label, colors))
            .into()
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
    /// Currently active Context Drawer plugin (`Tickets`, `Artifacts`, `Dictation`, `Helper`, or `Wasm`).
    pub(crate) active_plugin: ContextPluginId,
    /// True unless the `Dictation` tile was explicitly disabled (`SpeakTabMode::Hidden`).
    pub(crate) dictation_visible: bool,
    /// Docked OwO Helper panel focus and terminal styling props.
    pub(crate) helper_panel: HelperPanelProps,
    /// Cached per-addon local installation flags, background lifecycle progress, errors, and `Learn more` state.
    pub(crate) addons: &'a AddonLifecycleState,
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
    /// Total discovered artifacts count displayed on the Artifacts plugin tile without cloning the list on non-Artifacts tabs.
    pub(crate) artifacts_count: usize,
    /// Cached `OwO Speak` read-only transcripts state.
    pub(crate) transcripts: &'a TranscriptsPanelState,
    /// Registered custom Rust -> WASM plugin panels rendered as tiles in the Context Drawer grid.
    pub(crate) wasm_plugins: &'a [ContextDrawerWasmPluginSummary],
}

/// Tracks per-Session expand/collapse overrides for Global Context Right Panel sections (`#513`).
///
/// The active Session starts expanded and other open Sessions start collapsed until toggled;
/// clicking any header flips its effective expanded state with 0 Hz idle preserved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionSectionCollapseState {
    /// Explicit user expand (`true`) or collapse (`false`) overrides keyed by open `SessionId`.
    overrides: HashMap<SessionId, bool>,
}

impl SessionSectionCollapseState {
    /// Returns whether `session_id`'s section should render expanded (`is_active` by default unless toggled).
    pub(crate) fn is_expanded(&self, session_id: SessionId, is_active: bool) -> bool {
        self.overrides
            .get(&session_id)
            .copied()
            .unwrap_or(is_active)
    }

    /// Toggles `session_id`'s section from its current effective state and returns the new expanded state.
    pub(crate) fn toggle(&mut self, session_id: SessionId, is_active: bool) -> bool {
        let next = !self.is_expanded(session_id, is_active);
        self.overrides.insert(session_id, next);
        next
    }

    /// Drops stale overrides for Sessions that are no longer present in `open_sessions`.
    pub(crate) fn prune_closed(&mut self, open_sessions: &[Session]) {
        self.overrides
            .retain(|id, _| open_sessions.iter().any(|session| session.id == *id));
    }
}

/// Renders one clickable collapsible Session section header shared by Global Context Tickets and Artifacts (`#513`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_session_section_header(
    element_id: SharedString,
    session_title: &str,
    secondary_label: Option<&str>,
    count: usize,
    is_active: bool,
    is_expanded: bool,
    colors: ThemeColors,
    on_toggle: impl Fn(&mut CockpitShell, &mut Context<CockpitShell>) + 'static,
    cx: &mut Context<CockpitShell>,
) -> Stateful<Div> {
    let chevron = if is_expanded { "▾" } else { "▸" };
    let display_title = if session_title.trim().is_empty() {
        "Session"
    } else {
        session_title
    };

    div()
        .id(element_id)
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(if is_active {
            colors.bg_surface_active
        } else {
            colors.bg_surface
        }))
        .border_1()
        .border_color(rgb(if is_active {
            colors.border_accent
        } else {
            colors.border_subtle
        }))
        .hover(move |style| style.bg(rgb(colors.bg_surface_hover)))
        .flex()
        .items_center()
        .justify_between()
        .gap_1p5()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, _window, cx| {
                cx.stop_propagation();
                on_toggle(shell, cx);
            }),
        )
        .child(
            div()
                .flex_1()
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
                        .text_color(rgb(if is_active {
                            theme::contrasting_accent_fg(colors, colors.bg_surface)
                        } else {
                            colors.text_muted
                        }))
                        .child(chevron),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(display_title.to_string()),
                )
                .when_some(secondary_label, |row, label| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child("·"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(label.to_string()),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if is_active {
                    colors.text_primary
                } else {
                    colors.text_muted
                }))
                .child(format!("{count}")),
        )
}

/// Renders the collapsible Context Drawer with a draggable left-edge resize handle,
/// the Plugin Tile Grid at the top, and the active plugin's panel body underneath.
pub(crate) fn render_right_drawer(
    controller: &CockpitController,
    props: RightDrawerProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let tickets_count = props.tickets.global_context_ticket_count();
    let open_workspace_count = controller.sessions().len();
    let tickets_workspace_count = {
        let watched = props.tickets.watched_repos().len();
        if watched > 0 {
            watched
        } else {
            open_workspace_count
        }
    };
    let (global_discovered_count, artifacts_workspace_count): (usize, usize) =
        if props.active_plugin == ContextPluginId::Artifacts {
            let groups =
                artifact_webview::group_artifacts_by_session(controller, props.artifact_list.items);
            let total = groups.iter().map(|group| group.items.len()).sum();
            let active_groups = groups
                .iter()
                .filter(|group| !group.items.is_empty())
                .count();
            (
                total,
                if active_groups > 0 {
                    active_groups
                } else {
                    open_workspace_count
                },
            )
        } else {
            (props.artifacts_count, open_workspace_count)
        };
    let transcripts_count = props.transcripts.transcripts.len();
    let tickets_syncing = props.tickets.is_syncing();
    let tickets_has_error =
        props.tickets.status_error.is_some() || props.tickets.config_error.is_some();
    let artifacts_loading = props.artifact_list.loading_status.is_some();
    let transcripts_loading = props.transcripts.loading;
    let dictation_connected = props.transcripts.status.is_some();
    let dictation_listening = props.transcripts.is_live_dictating();
    let dictation_listening_elapsed_ms = props.transcripts.listening_elapsed_ms(props.now_ms);
    let dictation_has_error = props.transcripts.security_error.is_some();
    let dictation_installed = props.addons.is_installed(OwOAddonId::Speak);
    let helper_session = controller
        .helper_session_id()
        .and_then(|id| controller.session(id));
    let helper_status = helper_session.map(|session| session.status);
    let helper_running = helper_session.is_some();
    let helper_has_error =
        helper_session.is_some_and(|session| session.status == SessionStatus::Error);
    let coupled_driver = props.helper_panel.coupled_driver.clone();
    let is_coupled_browser = coupled_driver.is_some();
    let helper_focused = props.helper_panel.pane.read(cx).is_focused();

    let top_card: gpui::AnyElement = if let Some(driver) = coupled_driver.as_ref() {
        render_coupled_driver_top_card(driver, helper_status, colors).into_any_element()
    } else {
        let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
            active_plugin: &props.active_plugin,
            tickets_count,
            tickets_syncing,
            tickets_has_error,
            tickets_subtitle: props.tickets_subtitle,
            artifacts_count: global_discovered_count,
            artifacts_loading,
            dictation_visible: props.dictation_visible,
            dictation_installed,
            dictation_count: transcripts_count,
            dictation_connected,
            dictation_loading: transcripts_loading,
            dictation_has_error,
            dictation_busy_label: props.addons.busy_label(OwOAddonId::Speak),
            helper_running,
            helper_has_error,
            wasm_plugins: props.wasm_plugins,
        });

        let total_slots = tiles.len();
        let cols = if total_slots <= 4 {
            total_slots.max(1)
        } else {
            context_tile_grid_columns(total_slots, props.width_px)
        };
        let row_ranges = context_tile_row_ranges(total_slots, cols);

        let mut tile_grid = div()
            .id("context-drawer-plugin-tile-grid")
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .h(px(theme::PANEL_HEADER_HEIGHT_PX))
            .px(px(10.0))
            .rounded(px(theme::INSET_CARD_RADIUS_PX))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .bg(rgb(colors.bg_panel))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(6.0));

        for range in row_ranges {
            let mut row = div().w_full().min_w_0().flex().flex_row().gap(px(6.0));
            let slot_count = range.len();
            for slot_index in range {
                if let Some(tile) = tiles.get(slot_index) {
                    row = row.child(render_context_plugin_tile(tile, colors, cx));
                }
            }
            for _ in slot_count..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            tile_grid = tile_grid.child(row);
        }
        tile_grid.into_any_element()
    };

    let body = if is_coupled_browser {
        render_helper_context_panel(controller, props.helper_panel, colors, cx).into_any_element()
    } else {
        match &props.active_plugin {
            ContextPluginId::Tickets => {
                render_tickets_tab_content(controller, props.tickets, props.now_ms, colors, cx)
                    .into_any_element()
            }
            ContextPluginId::Artifacts => {
                render_artifact_tab_content(controller, props.artifact_list, colors, cx)
                    .into_any_element()
            }
            ContextPluginId::Dictation => render_transcripts_tab_content(
                props.transcripts,
                props.addons,
                props.now_ms,
                colors,
                cx,
            )
            .into_any_element(),
            ContextPluginId::Helper => {
                render_helper_context_panel(controller, props.helper_panel, colors, cx)
                    .into_any_element()
            }
            ContextPluginId::Wasm(panel_id) => {
                render_wasm_plugin_context_panel(panel_id, props.wasm_plugins, colors, cx)
                    .into_any_element()
            }
        }
    };

    let (footer_left, footer_right) = resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
        active_plugin: &props.active_plugin,
        coupled_driver_label: coupled_driver.as_ref().map(|d| d.driver_label.as_str()),
        helper_running,
        tickets_count,
        tickets_workspace_count,
        tickets_syncing,
        tickets_has_error,
        tickets_last_synced_at_ms: props.tickets.effective_last_synced_at_ms(),
        now_ms: props.now_ms,
        artifacts_loading,
        artifacts_count: global_discovered_count,
        artifacts_workspace_count,
        dictation_installed,
        dictation_connected,
        dictation_listening,
        dictation_listening_elapsed_ms,
        dictation_loading: transcripts_loading,
        dictation_has_error,
    });
    let tickets_status_clickable =
        coupled_driver.is_none() && props.active_plugin == ContextPluginId::Tickets;
    let footer_right_el = div()
        .id("right-drawer-footer-status")
        .flex_shrink_0()
        .whitespace_nowrap()
        .when(tickets_status_clickable, |status| {
            status
                .cursor_pointer()
                .rounded_sm()
                .px_1()
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .text_color(rgb(colors.text_primary))
                })
                .tooltip(simple_tooltip_builder("Refresh tickets", colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.refresh_tickets(cx);
                    }),
                )
        })
        .child(footer_right);
    let right_footer = div()
        .id("right-drawer-footer")
        .flex_shrink_0()
        .w_full()
        .h(px(STATUS_BAR_HEIGHT_PX))
        .px_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .text_size(px(10.5))
        .text_color(rgb(colors.text_muted))
        .child(div().overflow_hidden().whitespace_nowrap().child(footer_left))
        .child(footer_right_el);

    let resize_handle = div()
        .id("right-drawer-resize-handle")
        .flex_shrink_0()
        .w(px(theme::RIGHT_DRAWER_DIVIDER_WIDTH_PX))
        .h_full()
        .cursor(CursorStyle::ResizeColumn)
        .bg(if props.is_resizing {
            gpui::rgba(theme::accent_soft_rgba(colors))
        } else {
            rgb(colors.canvas_bg)
        })
        .hover(|style| style.bg(gpui::rgba(theme::accent_soft_rgba(colors))))
        .tooltip(simple_tooltip_builder(
            "Drag to resize · Double-click to reset width",
            colors,
        ))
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
        .bg(rgb(colors.canvas_bg))
        .child(resize_handle)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .gap(px(theme::INSET_CANVAS_GAP_PX))
                .flex()
                .flex_col()
                .child(top_card)
                .child(
                    div()
                        .id("right-drawer-body-card")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .min_w_0()
                        .rounded(px(theme::INSET_CARD_RADIUS_PX))
                        .border_1()
                        .border_color(gpui::rgba(right_drawer_body_card_border_rgba(
                            is_coupled_browser,
                            &props.active_plugin,
                            helper_focused,
                            colors,
                        )))
                        .bg(rgb(colors.bg_panel))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(body),
                )
                .child(right_footer),
        )
}

/// Inputs used to project passive left/right telemetry strings for the Row 3 Col 3 drawer footer.
struct RightDrawerFooterInputs<'a> {
    /// Active Context Drawer plugin tab.
    active_plugin: &'a ContextPluginId,
    /// Optional coupled browser driver label when a coupled browser Session is active.
    coupled_driver_label: Option<&'a str>,
    /// Whether the persistent Helper PTY is currently live.
    helper_running: bool,
    /// Total open tickets across watched workspaces.
    tickets_count: usize,
    /// Number of workspaces scoped for Tickets.
    tickets_workspace_count: usize,
    /// Whether Tickets are currently syncing from GitHub.
    tickets_syncing: bool,
    /// Whether Tickets currently have a sync or configuration error.
    tickets_has_error: bool,
    /// Monotonic timestamp (ms) of the last successful Tickets sync for the active scope.
    tickets_last_synced_at_ms: Option<u64>,
    /// Current monotonic timestamp (ms) for computing relative sync age.
    now_ms: u64,
    /// Whether artifact discovery is currently scanning.
    artifacts_loading: bool,
    /// Total discovered artifacts across live Sessions.
    artifacts_count: usize,
    /// Number of workspaces scoped for Artifacts.
    artifacts_workspace_count: usize,
    /// Whether the OwO Speak add-on is installed.
    dictation_installed: bool,
    /// Whether the OwO Speak daemon is connected.
    dictation_connected: bool,
    /// Whether live voice dictation is actively listening.
    dictation_listening: bool,
    /// Elapsed milliseconds for the active dictation listening session.
    dictation_listening_elapsed_ms: u64,
    /// Whether dictation transcripts are currently loading.
    dictation_loading: bool,
    /// Whether dictation has an active security/connection error.
    dictation_has_error: bool,
}

/// Formats a singular or plural noun phrase (`"1 workspace"` vs `"3 workspaces"`).
fn format_plural(count: usize, singular: &str, plural: &str) -> String {
    let noun = if count == 1 { singular } else { plural };
    format!("{count} {noun}")
}

/// Resolves passive `(left, right)` monospace telemetry copy for Row 3 Col 3 (`right-drawer-footer`, `RULE-024`).
///
/// Never emits redundant keyboard shortcuts such as `⌘B` (which belongs to Row 3 Col 1).
fn resolve_right_drawer_footer_labels(inputs: &RightDrawerFooterInputs<'_>) -> (String, String) {
    if let Some(driver_label) = inputs.coupled_driver_label {
        if !inputs.helper_running {
            return (
                "Lazy driver \u{00b7} Click to wake".to_string(),
                "idle".to_string(),
            );
        }
        let driver_name = driver_label.trim();
        let left = if driver_name.is_empty() {
            "\u{21c4} coupled".to_string()
        } else {
            format!("\u{21c4} coupled \u{00b7} {driver_name}")
        };
        return (left, "ready".to_string());
    }
    match inputs.active_plugin {
        ContextPluginId::Helper => (
            "Global Helper \u{00b7} all workspaces".to_string(),
            if inputs.helper_running {
                "ready"
            } else {
                "idle"
            }
            .to_string(),
        ),
        ContextPluginId::Tickets => {
            let left = if inputs.tickets_workspace_count > 0 {
                format!(
                    "{} open \u{00b7} {}",
                    inputs.tickets_count,
                    format_plural(inputs.tickets_workspace_count, "workspace", "workspaces")
                )
            } else {
                format!("{} open", inputs.tickets_count)
            };
            let right = if inputs.tickets_syncing {
                "syncing\u{2026}".to_string()
            } else if inputs.tickets_has_error {
                "sync error".to_string()
            } else if let Some(synced_at_ms) = inputs.tickets_last_synced_at_ms {
                format!(
                    "synced {}",
                    owo_mux_core::format_relative_sync_age(synced_at_ms, inputs.now_ms)
                )
            } else {
                "idle".to_string()
            };
            (left, right)
        }
        ContextPluginId::Artifacts => {
            let artifacts_label = format_plural(inputs.artifacts_count, "artifact", "artifacts");
            let left = if inputs.artifacts_workspace_count > 0 {
                format!(
                    "{artifacts_label} \u{00b7} {}",
                    format_plural(inputs.artifacts_workspace_count, "workspace", "workspaces")
                )
            } else {
                format!("{artifacts_label} \u{00b7} local")
            };
            let right = if inputs.artifacts_loading {
                "scanning\u{2026}"
            } else if inputs.artifacts_count > 0 {
                "ready"
            } else {
                "idle"
            };
            (left, right.to_string())
        }
        ContextPluginId::Dictation => {
            if inputs.dictation_listening {
                let elapsed =
                    transcripts::format_listening_elapsed(inputs.dictation_listening_elapsed_ms);
                return (format!("Listening \u{00b7} {elapsed}"), "live".to_string());
            }
            let right = if inputs.dictation_has_error {
                "error"
            } else if inputs.dictation_loading {
                "syncing\u{2026}"
            } else if inputs.dictation_connected {
                "ready"
            } else if !inputs.dictation_installed {
                "not installed"
            } else {
                "idle"
            };
            (
                "\u{2318}O \u{00d7}2 \u{00b7} OwO Speak".to_string(),
                right.to_string(),
            )
        }
        ContextPluginId::Wasm(_) => ("WASM \u{00b7} sandbox".to_string(), "ready".to_string()),
    }
}

/// Returns the stable GPUI element id for a Context Drawer plugin tile.
fn context_plugin_tile_element_id(id: &ContextPluginId) -> SharedString {
    match id {
        ContextPluginId::Tickets => SharedString::from("right-drawer-tab-tickets"),
        ContextPluginId::Artifacts => SharedString::from("right-drawer-tab-artifacts"),
        ContextPluginId::Dictation => SharedString::from("right-drawer-tab-transcripts"),
        ContextPluginId::Helper => SharedString::from("right-drawer-tab-helper"),
        ContextPluginId::Wasm(slug) => {
            SharedString::from(format!("right-drawer-plugin-wasm-{slug}"))
        }
    }
}

/// Vector icon variant rendered inside each icon-first Context Drawer plugin tile (Figma Page 17.2 Row A).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextTileIconKind {
    /// Ticket-stub vector icon (`Tickets`).
    TicketStub,
    /// Folded-page document vector icon (`Artifacts`).
    DocumentPage,
    /// Microphone vector icon (`Dictation`).
    Microphone,
    /// Terminal-prompt (`>_`) + sparkle vector icon (`Helper`).
    HelperPrompt,
    /// 2×2 module grid icon (custom Rust -> WASM plugins).
    ModuleGrid,
}

/// Maps a `ContextPluginId` to its Figma Page 17.2 Row A vector icon variant.
const fn context_tile_icon_kind(id: &ContextPluginId) -> ContextTileIconKind {
    match id {
        ContextPluginId::Tickets => ContextTileIconKind::TicketStub,
        ContextPluginId::Artifacts => ContextTileIconKind::DocumentPage,
        ContextPluginId::Dictation => ContextTileIconKind::Microphone,
        ContextPluginId::Helper => ContextTileIconKind::HelperPrompt,
        ContextPluginId::Wasm(_) => ContextTileIconKind::ModuleGrid,
    }
}

/// Returns `true` when the active theme's panel surface has bright perceived luma (BT.601 >= 148).
const fn is_light_panel_surface(colors: ThemeColors) -> bool {
    let r = (colors.bg_panel >> 16) & 0xFF;
    let g = (colors.bg_panel >> 8) & 0xFF;
    let b = colors.bg_panel & 0xFF;
    (299 * r + 587 * g + 114 * b) / 1_000 >= 148
}

/// Resolves the role accent RGB for `ContextPluginId::Tickets` (Blue, adapted for dark/light panels).
const fn tickets_role_accent_rgb(colors: ThemeColors) -> u32 {
    if is_light_panel_surface(colors) {
        TICKETS_ROLE_ACCENT_LIGHT
    } else {
        TICKETS_ROLE_ACCENT_DARK
    }
}

/// Resolves the role accent RGB for `ContextPluginId::Artifacts` (Pink/Rose, adapted for dark/light panels).
const fn artifacts_role_accent_rgb(colors: ThemeColors) -> u32 {
    if is_light_panel_surface(colors) {
        ARTIFACTS_ROLE_ACCENT_LIGHT
    } else {
        ARTIFACTS_ROLE_ACCENT_DARK
    }
}

/// Renders the shared folded-page vector document icon (`Artifacts` and Sidebar).
pub(super) fn render_document_page_icon(color: u32) -> gpui::AnyElement {
    render_document_page_vector_icon(color, CONTEXT_TILE_ICON_SIZE_PX)
}

/// Renders the shared 14×14 px 2×2 geometric module grid icon (`Control` and WASM plugins).
pub(super) fn render_module_grid_icon(color: u32) -> gpui::Div {
    let mut grid = div()
        .flex_shrink_0()
        .size(px(CONTEXT_TILE_ICON_SIZE_PX))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(2.0));
    for _ in 0..2 {
        grid = grid.child(
            div()
                .flex()
                .flex_row()
                .gap(px(2.0))
                .child(div().size(px(4.0)).rounded(px(1.0)).bg(rgb(color)))
                .child(div().size(px(4.0)).rounded(px(1.0)).bg(rgb(color))),
        );
    }
    grid
}

/// Renders a crisp Figma Page 17.2 Row A `1.5px` vector icon for a Context Drawer plugin tile.
fn render_context_plugin_icon(kind: ContextTileIconKind, color: u32) -> gpui::AnyElement {
    match kind {
        ContextTileIconKind::TicketStub => {
            render_ticket_stub_icon(color, CONTEXT_TILE_ICON_SIZE_PX)
        }
        ContextTileIconKind::DocumentPage => {
            render_document_page_vector_icon(color, CONTEXT_TILE_ICON_SIZE_PX)
        }
        ContextTileIconKind::Microphone => render_microphone_icon(color, CONTEXT_TILE_ICON_SIZE_PX),
        ContextTileIconKind::HelperPrompt => {
            render_helper_terminal_sparkle_icon(color, CONTEXT_TILE_ICON_SIZE_PX)
        }
        ContextTileIconKind::ModuleGrid => render_module_grid_icon(color).into_any_element(),
    }
}

/// Resolves the Row 2 Col 3 body-card border RGBA (`0xRRGGBBAA`) matching the active drawer role:
/// Brass (`--accent-border`) when coupled to a Browser session, Blue for `Tickets`, Pink/Rose for
/// `Artifacts`, Emerald/Green (`--status-running`) for `Dictation`, Purple (`--purple-border`) for
/// `Helper`, and neutral `--border-subtle` for WASM plugins.
///
/// When `helper_focused` is true, elevates the rounded card border to full-strength (`0xFF`)
/// `accent_primary` (coupled browser driver) or `helper_accent` (`Helper` tab); other tabs stay
/// unaffected.
const fn right_drawer_body_card_border_rgba(
    is_coupled_browser: bool,
    active_plugin: &ContextPluginId,
    helper_focused: bool,
    colors: ThemeColors,
) -> u32 {
    if is_coupled_browser {
        if helper_focused {
            theme::rgba_with_alpha(colors.accent_primary, 0xFF)
        } else {
            right_column_card_border_rgba(true, colors)
        }
    } else {
        match active_plugin {
            ContextPluginId::Tickets => {
                theme::rgba_with_alpha(tickets_role_accent_rgb(colors), ROLE_TINT_BORDER_ALPHA)
            }
            ContextPluginId::Artifacts => {
                theme::rgba_with_alpha(artifacts_role_accent_rgb(colors), ROLE_TINT_BORDER_ALPHA)
            }
            ContextPluginId::Dictation => {
                theme::rgba_with_alpha(colors.status_running, ROLE_TINT_BORDER_ALPHA)
            }
            ContextPluginId::Helper => {
                if helper_focused {
                    theme::rgba_with_alpha(colors.helper_accent, 0xFF)
                } else {
                    right_column_card_border_rgba(false, colors)
                }
            }
            ContextPluginId::Wasm(_) => theme::rgba_with_alpha(colors.border_subtle, 0xFF),
        }
    }
}

/// Resolved role-scoped colors for one Row 1 Col 3 Context Drawer plugin tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContextPluginTileStyle {
    /// Tile background RGBA (`0xRRGGBBAA`).
    bg_rgba: u32,
    /// Tile border RGBA (`0xRRGGBBAA`).
    border_rgba: u32,
    /// Tile hover border RGB (`0xRRGGBB`).
    hover_border_rgb: u32,
    /// Vector icon RGB (`0xRRGGBB`).
    icon_color: u32,
}

/// Resolves role-scoped colors for a Row 1 Col 3 Context Drawer plugin tile.
///
/// Active tiles use their role-tinted soft fill, 1px border, and icon color: Blue for `Tickets`,
/// Pink/Rose for `Artifacts`, Emerald/Green for `Dictation`, Purple for `Helper`, and neutral
/// surface active for WASM plugins. Inactive tiles stay neutral until hovered.
fn resolve_context_plugin_tile_style(
    plugin_id: &ContextPluginId,
    selected: bool,
    colors: ThemeColors,
) -> ContextPluginTileStyle {
    let hover_border_rgb = match plugin_id {
        ContextPluginId::Tickets => tickets_role_accent_rgb(colors),
        ContextPluginId::Artifacts => artifacts_role_accent_rgb(colors),
        ContextPluginId::Dictation => colors.status_running,
        ContextPluginId::Helper => colors.helper_accent,
        ContextPluginId::Wasm(_) => colors.border_subtle,
    };

    if !selected {
        return ContextPluginTileStyle {
            bg_rgba: theme::rgba_with_alpha(colors.bg_surface, 0xFF),
            border_rgba: theme::rgba_with_alpha(colors.border_subtle, 0xFF),
            hover_border_rgb,
            icon_color: colors.text_secondary,
        };
    }

    match plugin_id {
        ContextPluginId::Tickets => {
            let accent = tickets_role_accent_rgb(colors);
            ContextPluginTileStyle {
                bg_rgba: theme::rgba_with_alpha(accent, ROLE_TINT_SOFT_ALPHA),
                border_rgba: theme::rgba_with_alpha(accent, ROLE_TINT_BORDER_ALPHA),
                hover_border_rgb,
                icon_color: accent,
            }
        }
        ContextPluginId::Artifacts => {
            let accent = artifacts_role_accent_rgb(colors);
            ContextPluginTileStyle {
                bg_rgba: theme::rgba_with_alpha(accent, ROLE_TINT_SOFT_ALPHA),
                border_rgba: theme::rgba_with_alpha(accent, ROLE_TINT_BORDER_ALPHA),
                hover_border_rgb,
                icon_color: accent,
            }
        }
        ContextPluginId::Dictation => ContextPluginTileStyle {
            bg_rgba: theme::rgba_with_alpha(colors.status_running, ROLE_TINT_SOFT_ALPHA),
            border_rgba: theme::rgba_with_alpha(colors.status_running, ROLE_TINT_BORDER_ALPHA),
            hover_border_rgb,
            icon_color: colors.status_running,
        },
        ContextPluginId::Helper => ContextPluginTileStyle {
            bg_rgba: theme::helper_soft_rgba(colors),
            border_rgba: theme::helper_card_border_rgba(colors),
            hover_border_rgb,
            icon_color: colors.helper_text,
        },
        ContextPluginId::Wasm(_) => ContextPluginTileStyle {
            bg_rgba: theme::rgba_with_alpha(colors.bg_surface_active, 0xFF),
            border_rgba: theme::rgba_with_alpha(colors.border_subtle, 0xFF),
            hover_border_rgb,
            icon_color: theme::contrasting_accent_ui(colors, colors.bg_surface_active),
        },
    }
}

/// Renders one uniform icon-only plugin tile button with hover tooltip inside the pinned Context Drawer grid.
fn render_context_plugin_tile(
    tile: &ContextPluginTile,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let element_id = context_plugin_tile_element_id(&tile.id);
    let plugin_id = tile.id.clone();
    let tile_style = resolve_context_plugin_tile_style(&tile.id, tile.selected, colors);

    div()
        .id(element_id)
        .flex_1()
        .min_w_0()
        .h(px(CONTEXT_TILE_HEIGHT_PX))
        .px_1()
        .rounded(px(7.0))
        .border_1()
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(tile_style.bg_rgba))
        .border_color(gpui::rgba(tile_style.border_rgba))
        .hover(move |style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(tile_style.hover_border_rgb))
        })
        .tooltip(simple_tooltip_builder(tile.tooltip.clone(), colors))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_context_plugin(plugin_id.clone(), window, cx);
            }),
        )
        .child(render_context_plugin_icon(
            context_tile_icon_kind(&tile.id),
            tile_style.icon_color,
        ))
}

/// Configuration for a standardized vertically and horizontally centered empty-state panel.
pub(crate) struct EmptyStatePanelSpec {
    /// Stable GPUI element id for the outer centered container.
    pub(crate) id: &'static str,
    /// Optional semibold primary heading displayed above `body`.
    pub(crate) heading: Option<SharedString>,
    /// Centered body copy explaining the empty/no-context state.
    pub(crate) body: SharedString,
    /// Stable GPUI element id for the primary action button.
    pub(crate) action_id: &'static str,
    /// Action button label shown directly below `body`.
    pub(crate) action_label: &'static str,
    /// Hover tooltip for the primary action button.
    pub(crate) action_tooltip: &'static str,
    /// Optional border color override for the action button (defaults to `colors.accent_primary`).
    pub(crate) action_border_color: Option<u32>,
}

/// Renders a standardized vertically and horizontally centered empty-state panel with centered text
/// and a themed clickable action button directly below.
///
/// Must NOT be mounted inside `.overflow_y_scroll()`, which collapses GPUI/Taffy flex children to
/// intrinsic height instead of centering vertically.
pub(crate) fn render_empty_state_panel<F>(
    spec: EmptyStatePanelSpec,
    colors: ThemeColors,
    on_action: F,
    cx: &mut Context<CockpitShell>,
) -> Stateful<Div>
where
    F: Fn(&mut CockpitShell, &mut Window, &mut Context<CockpitShell>) + 'static,
{
    let border_color = spec.action_border_color.unwrap_or(colors.accent_primary);
    let hover_border_color = spec
        .action_border_color
        .unwrap_or(colors.accent_primary_hover);

    div()
        .id(spec.id)
        .flex_1()
        .w_full()
        .h_full()
        .min_w_0()
        .min_h_0()
        .p_4()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .text_center()
        .gap_2()
        .when_some(spec.heading, |el, heading| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_center()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_primary))
                    .child(heading),
            )
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_center()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(spec.body),
        )
        .child(
            div()
                .id(spec.action_id)
                .flex_shrink_0()
                .px_2p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .bg(rgb(colors.bg_surface_active))
                .border_1()
                .border_color(rgb(border_color))
                .text_color(rgb(colors.text_primary))
                .hover(move |style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(hover_border_color))
                })
                .tooltip(simple_tooltip_builder(spec.action_tooltip, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        on_action(shell, window, cx);
                    }),
                )
                .child(spec.action_label),
        )
}

/// Renders the read-only host card for an active registered Rust -> WASM plugin inside the Context Drawer body.
fn render_wasm_plugin_context_panel(
    panel_id: &str,
    wasm_plugins: &[ContextDrawerWasmPluginSummary],
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let Some(summary) = wasm_plugins.iter().find(|plugin| plugin.id == panel_id) else {
        return render_empty_state_panel(
            EmptyStatePanelSpec {
                id: "wasm-plugin-empty-state",
                heading: Some(SharedString::from(panel_id.to_string())),
                body: SharedString::from("Plugin is not registered in OwO Control."),
                action_id: "wasm-plugin-open-control-button",
                action_label: "Open Control",
                action_tooltip: "Open OwO Control to manage registered plugins",
                action_border_color: None,
            },
            colors,
            |shell, window, cx| shell.open_owo_control_webview(Some(window), cx),
            cx,
        )
        .into_any_element();
    };
    let trimmed = summary.title.trim();
    let title = if trimmed.is_empty() {
        summary.id.as_str()
    } else {
        trimmed
    }
    .to_string();
    let revision = summary.revision;
    let status_label = "Active · Read-only host";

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
                                        .text_color(rgb(theme::contrasting_accent_fg(
                                            colors,
                                            colors.bg_panel,
                                        )))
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
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::ImageFormat;
    use owo_mux_core::{ContextPluginId, HostId, ThemeColors, ThemePreset};

    use super::{
        CONTEXT_TILE_HEIGHT_PX, CONTEXT_TILE_ICON_SIZE_PX, ContextTileIconKind,
        PRODUCT_LOGO_SIZE_PX, ROLE_TINT_BORDER_ALPHA, ROLE_TINT_SOFT_ALPHA,
        RightDrawerFooterInputs, SimpleTooltip, artifacts_role_accent_rgb,
        cached_product_logo_image, context_plugin_tile_element_id, context_tile_icon_kind,
        resolve_context_plugin_tile_style, resolve_right_drawer_footer_labels,
        right_drawer_body_card_border_rgba, tickets_role_accent_rgb, vector_icons,
    };

    #[test]
    fn right_drawer_footer_emits_passive_telemetry_without_redundant_cmd_b() {
        let base = RightDrawerFooterInputs {
            active_plugin: &ContextPluginId::Tickets,
            coupled_driver_label: None,
            helper_running: false,
            tickets_count: 8,
            tickets_workspace_count: 4,
            tickets_syncing: false,
            tickets_has_error: false,
            tickets_last_synced_at_ms: Some(10_000),
            now_ms: 24_000,
            artifacts_loading: false,
            artifacts_count: 3,
            artifacts_workspace_count: 2,
            dictation_installed: true,
            dictation_connected: true,
            dictation_listening: false,
            dictation_listening_elapsed_ms: 0,
            dictation_loading: false,
            dictation_has_error: false,
        };
        let (left, right) = resolve_right_drawer_footer_labels(&base);
        assert_eq!(left, "8 open · 4 workspaces");
        assert!(right.starts_with("synced "));
        assert_ne!(right, "⌘B");

        let (single_left, syncing_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                tickets_count: 1,
                tickets_workspace_count: 1,
                tickets_syncing: true,
                ..base
            });
        assert_eq!(single_left, "1 open · 1 workspace");
        assert_eq!(syncing_right, "syncing…");

        let (art_left, art_right) = resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
            active_plugin: &ContextPluginId::Artifacts,
            ..base
        });
        assert_eq!(art_left, "3 artifacts · 2 workspaces");
        assert_eq!(art_right, "ready");

        let (art_empty_left, art_empty_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                active_plugin: &ContextPluginId::Artifacts,
                artifacts_count: 0,
                artifacts_workspace_count: 0,
                ..base
            });
        assert_eq!(art_empty_left, "0 artifacts · local");
        assert_eq!(art_empty_right, "idle");

        let (dict_left, dict_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                active_plugin: &ContextPluginId::Dictation,
                ..base
            });
        assert_eq!(dict_left, "⌘O ×2 · OwO Speak");
        assert_eq!(dict_right, "ready");

        let (dict_live_left, dict_live_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                active_plugin: &ContextPluginId::Dictation,
                dictation_listening: true,
                dictation_listening_elapsed_ms: 8_200,
                ..base
            });
        assert_eq!(dict_live_left, "Listening · 00:08.2");
        assert_eq!(dict_live_right, "live");

        let (helper_left, helper_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                active_plugin: &ContextPluginId::Helper,
                helper_running: true,
                ..base
            });
        assert_eq!(helper_left, "Global Helper · all workspaces");
        assert_eq!(helper_right, "ready");

        let (_, wasm_right) = resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
            active_plugin: &ContextPluginId::Wasm("perf-hud".into()),
            ..base
        });
        assert_eq!(wasm_right, "ready");

        let (coupled_left, coupled_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                coupled_driver_label: Some("Chrome"),
                helper_running: true,
                ..base
            });
        assert_eq!(coupled_left, "⇄ coupled · Chrome");
        assert_eq!(coupled_right, "ready");

        let (standby_left, standby_right) =
            resolve_right_drawer_footer_labels(&RightDrawerFooterInputs {
                coupled_driver_label: Some("Chrome"),
                helper_running: false,
                ..base
            });
        assert_eq!(standby_left, "Lazy driver · Click to wake");
        assert_eq!(standby_right, "idle");
    }
    use crate::theme;

    #[test]
    fn simple_tooltip_preserves_copy_theme_and_max_width_contract() {
        let colors = ThemeColors::from_preset(ThemePreset::Nord);
        let tooltip = SimpleTooltip::new("Switch between Sessions", colors);
        assert_eq!(tooltip.text.as_ref(), "Switch between Sessions");
        assert_eq!(tooltip.colors, colors);
        assert_eq!(tooltip.placement, super::TooltipPlacement::BelowCursor);
        let upward = SimpleTooltip::above_cursor("Pop out in external browser", colors);
        assert_eq!(upward.text.as_ref(), "Pop out in external browser");
        assert_eq!(upward.colors, colors);
        assert_eq!(upward.placement, super::TooltipPlacement::AboveCursor);
        const {
            assert!(theme::TOOLTIP_MAX_WIDTH_PX == 240.0);
        }
    }

    #[test]
    fn upward_center_webview_header_tooltip_stays_strictly_above_wkwebview_and_inside_window() {
        let header_top_px = theme::INSET_CANVAS_PADDING_PX
            + theme::AMBIENT_SLIVER_HEIGHT_PX
            + theme::INSET_CANVAS_GAP_PX
            + 1.0;
        let header_bottom_px = header_top_px + theme::ROW2_SUB_BAR_HEIGHT_PX;
        let button_top_px = header_top_px + (theme::ROW2_SUB_BAR_HEIGHT_PX - 24.0) / 2.0;
        let button_bottom_px = button_top_px + 24.0;

        for bubble_height_px in [26.0_f32, 42.0_f32] {
            for cursor_y_px in [
                button_top_px,
                (button_top_px + button_bottom_px) / 2.0,
                button_bottom_px,
            ] {
                let (top_y, bottom_y) =
                    super::upward_tooltip_vertical_bounds(cursor_y_px, bubble_height_px);
                assert!(
                    top_y >= 0.0,
                    "upward tooltip top ({top_y}) must stay inside window for cursor_y={cursor_y_px}"
                );
                assert!(
                    bottom_y < header_bottom_px,
                    "upward tooltip bottom ({bottom_y}) must stay strictly above WKWebView top ({header_bottom_px}) for cursor_y={cursor_y_px}, height={bubble_height_px}"
                );
            }
        }
    }

    #[test]
    fn context_plugin_tile_element_id_maps_all_variants() {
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
            context_plugin_tile_element_id(&ContextPluginId::Helper).as_ref(),
            "right-drawer-tab-helper"
        );
        assert_eq!(
            context_plugin_tile_element_id(&ContextPluginId::Wasm("perf-hud".into())).as_ref(),
            "right-drawer-plugin-wasm-perf-hud"
        );
    }

    #[test]
    fn render_context_plugin_tile_is_icon_first_without_text_labels_and_keeps_hover_tooltip() {
        let source = include_str!("mod.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        let tile_fn = prod
            .split("fn render_context_plugin_tile(")
            .nth(1)
            .and_then(|rest| rest.split("\n/// Renders the read-only host card").next())
            .unwrap_or("");
        assert!(
            !tile_fn.is_empty(),
            "render_context_plugin_tile should exist in panels/mod.rs"
        );
        assert!(
            !tile_fn.contains("tile.title"),
            "icon-first Context Drawer tile must not render tile.title inside the button"
        );
        assert!(
            !tile_fn.contains("tile.subtitle"),
            "icon-first Context Drawer tile must not render tile.subtitle inside the button"
        );
        assert!(
            !tile_fn.contains("tile.glyph"),
            "icon-only Context Drawer tile must use custom geometric GPUI icons instead of Unicode tile.glyph"
        );
        assert!(
            !tile_fn.contains("tile.status_dot"),
            "icon-only Context Drawer tile must not render noisy status dots inside the 4-tab bar"
        );
        assert!(
            !tile_fn.contains("tile.count"),
            "icon-only Context Drawer tile must not render numeric counts inside the 4-tab bar"
        );
        assert!(
            tile_fn.contains("render_context_plugin_icon("),
            "icon-only Context Drawer tile must render a custom geometric GPUI icon"
        );
        assert!(
            tile_fn.contains(".tooltip(simple_tooltip_builder(tile.tooltip.clone(), colors))"),
            "icon-first Context Drawer tile must attach simple_tooltip_builder hover tooltip"
        );
        assert!(
            tile_fn.contains(".hover("),
            "icon-first Context Drawer tile must pair .tooltip(...) with .hover(...)"
        );
    }

    #[test]
    fn context_tile_icon_kind_and_colors_cover_all_plugins_and_fit_icon_box() {
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Tickets),
            ContextTileIconKind::TicketStub
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Artifacts),
            ContextTileIconKind::DocumentPage
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Dictation),
            ContextTileIconKind::Microphone
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Helper),
            ContextTileIconKind::HelperPrompt
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Wasm("perf-hud".into())),
            ContextTileIconKind::ModuleGrid
        );

        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            for plugin in [
                ContextPluginId::Tickets,
                ContextPluginId::Artifacts,
                ContextPluginId::Dictation,
                ContextPluginId::Helper,
                ContextPluginId::Wasm("perf-hud".into()),
            ] {
                let active_style = resolve_context_plugin_tile_style(&plugin, true, colors);
                assert!(
                    theme::wcag_contrast_ratio(
                        theme::rgb_from_u32(active_style.icon_color),
                        theme::rgb_from_u32(colors.bg_panel),
                    ) >= 3.0,
                    "{preset:?} active {plugin:?} plugin tile icon contrast < 3.0:1"
                );
                let inactive_style = resolve_context_plugin_tile_style(&plugin, false, colors);
                assert_eq!(inactive_style.icon_color, colors.text_secondary);
            }
        }

        const {
            assert!(CONTEXT_TILE_HEIGHT_PX == 30.0);
            assert!(CONTEXT_TILE_ICON_SIZE_PX == 15.0);
            assert!(vector_icons::UTILITY_ICON_STROKE_PX == 1.5);
            assert!(vector_icons::ACTION_ICON_STROKE_PX == 1.75);
        }
    }

    #[test]
    fn embedded_product_logo_decodes_with_valid_dimensions_and_caches_arc() {
        let first = cached_product_logo_image();
        let second = cached_product_logo_image();
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "product logo Image must be initialized once and reused across frames"
        );
        assert_eq!(first.format(), ImageFormat::Png);
        assert!(first.bytes().starts_with(b"\x89PNG\r\n\x1a\n"));
        const {
            assert!(PRODUCT_LOGO_SIZE_PX <= theme::PANEL_HEADER_HEIGHT_PX);
        }
    }

    #[test]
    fn session_section_collapse_state_defaults_active_expanded_toggles_cleanly_and_prunes_closed()
    -> Result<(), owo_mux_core::CoreError> {
        use owo_mux_core::{CockpitController, Host};

        let host_id = HostId::new("local");
        let mut controller = CockpitController::new(Host::local(host_id.clone(), "Local"));
        let s1 = controller.create_session(&host_id, "alpha".into(), None)?;
        let s2 = controller.create_session(&host_id, "beta".into(), None)?;
        let mut collapse = super::SessionSectionCollapseState::default();

        assert!(collapse.is_expanded(s1, true));
        assert!(!collapse.is_expanded(s2, false));

        assert!(!collapse.toggle(s1, true));
        assert!(!collapse.is_expanded(s1, true));
        assert!(collapse.toggle(s1, true));
        assert!(collapse.is_expanded(s1, true));

        assert!(collapse.toggle(s2, false));
        assert!(collapse.is_expanded(s2, false));
        assert!(!collapse.toggle(s2, false));
        assert!(!collapse.is_expanded(s2, false));

        controller.close_session(s2)?;
        collapse.prune_closed(controller.sessions());
        assert!(collapse.is_expanded(s1, true));
        assert!(!collapse.is_expanded(s2, false));
        Ok(())
    }

    #[test]
    fn empty_state_helper_and_all_panels_center_vertically_horizontally_with_action_buttons()
    -> Result<(), owo_mux_core::CoreError> {
        fn prod_section<'a>(src: &'a str, name: &str) -> Result<&'a str, owo_mux_core::CoreError> {
            src.split("\n#[cfg(test)]\nmod tests").next().ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", format!("missing prod section in {name}"))
            })
        }

        let mod_prod = prod_section(include_str!("mod.rs"), "mod.rs")?;
        let helper_start = mod_prod
            .find("pub(crate) fn render_empty_state_panel")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing render_empty_state_panel"))?;
        let wasm_start = mod_prod
            .find("fn render_wasm_plugin_context_panel")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing render_wasm_plugin_context_panel"))?;
        let helper_body = &mod_prod[helper_start..wasm_start];
        for required in [
            ".flex_1()",
            ".w_full()",
            ".h_full()",
            ".min_w_0()",
            ".min_h_0()",
            ".flex()",
            ".flex_col()",
            ".items_center()",
            ".justify_center()",
            ".text_center()",
            ".gap_2()",
            ".on_mouse_down(",
            ".child(spec.action_label)",
        ] {
            assert!(
                helper_body.contains(required),
                "render_empty_state_panel must include `{required}`"
            );
        }
        assert!(
            !helper_body.contains(".overflow_y_scroll()"),
            "render_empty_state_panel must not mount inside overflow_y_scroll()"
        );

        let wasm_body = &mod_prod[wasm_start..];
        assert!(wasm_body.contains("render_empty_state_panel("));
        assert!(wasm_body.contains("\"Open Control\""));
        assert!(wasm_body.contains("open_owo_control_webview"));

        let cockpit_prod = prod_section(
            include_str!("../cockpit_shell/terminal_surface.rs"),
            "cockpit_shell/terminal_surface.rs",
        )?;
        assert!(cockpit_prod.contains("\"terminal-empty-placeholder\""));
        assert!(cockpit_prod.contains("render_empty_state_panel("));
        assert!(cockpit_prod.contains("\"terminal-empty-new-session-button\""));

        let sidebar_prod = prod_section(include_str!("sidebar.rs"), "sidebar.rs")?;
        assert!(sidebar_prod.contains("when(!bypass_sidebar_scroll"));
        assert!(sidebar_prod.contains("render_empty_state_panel("));
        assert!(sidebar_prod.contains("\"sidebar-empty-new-session-button\""));

        let tickets_prod = prod_section(include_str!("tickets.rs"), "tickets.rs")?;
        assert!(tickets_prod.contains("when(!bypass_scroll"));
        assert!(tickets_prod.contains("render_empty_state_panel("));
        assert!(tickets_prod.contains("\"tickets-empty-new-session-button\""));
        assert!(tickets_prod.contains("\"tickets-empty-refresh-button\""));

        let artifacts_prod = prod_section(include_str!("artifact_webview.rs"), "artifact_webview.rs")?;
        assert!(artifacts_prod.contains("render_empty_state_panel("));
        assert!(artifacts_prod.contains("\"artifact-empty-new-session-button\""));
        assert!(artifacts_prod.contains("\"artifact-empty-refresh-button\""));

        let addons_prod = prod_section(include_str!("addons.rs"), "addons.rs")?;
        let addon_shell_start = addons_prod
            .find("fn render_inline_addon_card_shell")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing render_inline_addon_card_shell"))?;
        let addon_shell_body = &addons_prod[addon_shell_start..];
        for required in [
            ".h_full()",
            ".items_center()",
            ".when(!needs_scroll, |el| el.justify_center())",
            ".text_center()",
            ".when(needs_scroll, |el| el.overflow_y_scroll())",
        ] {
            assert!(
                addon_shell_body.contains(required),
                "render_inline_addon_card_shell must include `{required}`"
            );
        }

        let transcripts_prod = prod_section(include_str!("transcripts.rs"), "transcripts.rs")?;
        let socket_off_start = transcripts_prod
            .find("\"speak-socket-off-empty-state\"")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing speak-socket-off-empty-state"))?;
        let socket_off_end = transcripts_prod[socket_off_start..]
            .find("SpeakFilterTab::Snippets")
            .map(|offset| socket_off_start + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing SpeakFilterTab::Snippets")
            })?;
        let socket_off_body = &transcripts_prod[socket_off_start..socket_off_end];
        for required in [
            ".h_full()",
            ".items_center()",
            ".justify_center()",
            ".text_center()",
            "\"Launch OwO Speak\"",
        ] {
            assert!(
                socket_off_body.contains(required),
                "Dictation socket-off empty state must include `{required}`"
            );
        }
        assert!(transcripts_prod.contains("\"speak-transcripts-empty-refresh-button\""));
        assert!(transcripts_prod.contains("\"speak-snippets-empty-refresh-button\""));

        let helper_prod = prod_section(include_str!("helper.rs"), "helper.rs")?;
        assert!(helper_prod.contains("\"right-drawer-helper-empty\""));
        assert!(helper_prod.contains("render_empty_state_panel("));
        assert!(helper_prod.contains("\"Launch Helper\""));
        Ok(())
    }

    #[test]
    fn right_drawer_role_tints_match_active_plugin_matrix_and_coupled_brass() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            let tickets_rgb = tickets_role_accent_rgb(colors);
            let artifacts_rgb = artifacts_role_accent_rgb(colors);
            let dictation_rgb = colors.status_running;
            let purple_soft = theme::helper_soft_rgba(colors);
            let purple_border = theme::helper_card_border_rgba(colors);
            let neutral_surface = theme::rgba_with_alpha(colors.bg_surface, 0xFF);
            let neutral_surface_active = theme::rgba_with_alpha(colors.bg_surface_active, 0xFF);
            let neutral_border = theme::rgba_with_alpha(colors.border_subtle, 0xFF);

            let tickets_tile =
                resolve_context_plugin_tile_style(&ContextPluginId::Tickets, true, colors);
            assert_eq!(
                tickets_tile.bg_rgba,
                theme::rgba_with_alpha(tickets_rgb, ROLE_TINT_SOFT_ALPHA)
            );
            assert_eq!(
                tickets_tile.border_rgba,
                theme::rgba_with_alpha(tickets_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(tickets_tile.icon_color, tickets_rgb);
            assert_eq!(tickets_tile.hover_border_rgb, tickets_rgb);
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &ContextPluginId::Tickets, false, colors),
                theme::rgba_with_alpha(tickets_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &ContextPluginId::Tickets, true, colors),
                theme::rgba_with_alpha(tickets_rgb, ROLE_TINT_BORDER_ALPHA)
            );

            let artifacts_tile =
                resolve_context_plugin_tile_style(&ContextPluginId::Artifacts, true, colors);
            assert_eq!(
                artifacts_tile.bg_rgba,
                theme::rgba_with_alpha(artifacts_rgb, ROLE_TINT_SOFT_ALPHA)
            );
            assert_eq!(
                artifacts_tile.border_rgba,
                theme::rgba_with_alpha(artifacts_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(artifacts_tile.icon_color, artifacts_rgb);
            assert_eq!(artifacts_tile.hover_border_rgb, artifacts_rgb);
            assert_eq!(
                right_drawer_body_card_border_rgba(
                    false,
                    &ContextPluginId::Artifacts,
                    false,
                    colors
                ),
                theme::rgba_with_alpha(artifacts_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(
                    false,
                    &ContextPluginId::Artifacts,
                    true,
                    colors
                ),
                theme::rgba_with_alpha(artifacts_rgb, ROLE_TINT_BORDER_ALPHA)
            );

            let dictation_tile =
                resolve_context_plugin_tile_style(&ContextPluginId::Dictation, true, colors);
            assert_eq!(
                dictation_tile.bg_rgba,
                theme::rgba_with_alpha(dictation_rgb, ROLE_TINT_SOFT_ALPHA)
            );
            assert_eq!(
                dictation_tile.border_rgba,
                theme::rgba_with_alpha(dictation_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(dictation_tile.icon_color, dictation_rgb);
            assert_eq!(dictation_tile.hover_border_rgb, dictation_rgb);
            assert_eq!(
                right_drawer_body_card_border_rgba(
                    false,
                    &ContextPluginId::Dictation,
                    false,
                    colors
                ),
                theme::rgba_with_alpha(dictation_rgb, ROLE_TINT_BORDER_ALPHA)
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(
                    false,
                    &ContextPluginId::Dictation,
                    true,
                    colors
                ),
                theme::rgba_with_alpha(dictation_rgb, ROLE_TINT_BORDER_ALPHA)
            );

            let helper_tile =
                resolve_context_plugin_tile_style(&ContextPluginId::Helper, true, colors);
            assert_eq!(helper_tile.bg_rgba, purple_soft);
            assert_eq!(helper_tile.border_rgba, purple_border);
            assert_eq!(helper_tile.icon_color, colors.helper_text);
            assert_eq!(helper_tile.hover_border_rgb, colors.helper_accent);
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &ContextPluginId::Helper, false, colors),
                purple_border
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &ContextPluginId::Helper, true, colors),
                theme::rgba_with_alpha(colors.helper_accent, 0xFF)
            );

            let wasm_id = ContextPluginId::Wasm("perf-hud".into());
            let wasm_tile = resolve_context_plugin_tile_style(&wasm_id, true, colors);
            assert_eq!(wasm_tile.bg_rgba, neutral_surface_active);
            assert_eq!(wasm_tile.border_rgba, neutral_border);
            assert_eq!(wasm_tile.hover_border_rgb, colors.border_subtle);
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &wasm_id, false, colors),
                neutral_border
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(false, &wasm_id, true, colors),
                neutral_border
            );

            for plugin in [
                ContextPluginId::Tickets,
                ContextPluginId::Artifacts,
                ContextPluginId::Dictation,
                ContextPluginId::Helper,
                wasm_id,
            ] {
                let inactive_tile = resolve_context_plugin_tile_style(&plugin, false, colors);
                assert_eq!(inactive_tile.bg_rgba, neutral_surface);
                assert_eq!(inactive_tile.border_rgba, neutral_border);
                assert_eq!(inactive_tile.icon_color, colors.text_secondary);
            }

            assert_eq!(
                right_drawer_body_card_border_rgba(true, &ContextPluginId::Tickets, false, colors),
                theme::accent_card_border_rgba(colors)
            );
            assert_eq!(
                right_drawer_body_card_border_rgba(true, &ContextPluginId::Tickets, true, colors),
                theme::rgba_with_alpha(colors.accent_primary, 0xFF)
            );
        }
    }
}
