mod addons;
mod ambient_sliver;
mod ambient_vector;
mod artifact_webview;
mod buddies_sliver;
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

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use gpui::{
    AnyView, App, Context, CursorStyle, Div, FontWeight, Image, ImageFormat, ImageSource,
    MouseButton, ObjectFit, Render, SharedString, Stateful, Window, div, img, prelude::*, px, rgb,
};
use owo_mux_core::{
    CockpitController, ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId,
    ContextPluginStatusDot, ContextPluginTile, ContextUsageLevel, OwOAddonId, Session, SessionId,
    SessionStatus, ThemeColors, build_context_plugin_tiles, context_tile_grid_columns,
    context_tile_row_ranges,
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
pub(crate) use buddies_sliver::{
    BuddiesSliverState, BuddyCharacterPickerState, BuddyCharacterPickerViewport,
    active_builtin_icon_for_session, apply_buddy_picker_sprite, render_buddy_character_picker,
    select_buddy_picker_custom_tab, select_buddy_picker_local_pack, select_buddy_picker_pack,
    toggle_buddy_character_picker_with_local_pack,
};
pub(crate) use center_webview::{CenterStageWebViewHost, render_center_stage_webview_panel};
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
pub(crate) use status_bar::{STATUS_BAR_HEIGHT_PX, render_status_bar};
pub(crate) use system_monitor::{
    OWO_MONITOR_SESSION_TITLE, SystemMonitorState, find_live_owo_monitor_session,
    resolve_owo_monitor_binary,
};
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

/// Diameter in logical pixels of the status indicator dot on Context Drawer plugin tiles (6 px matches `TICKET_STATUS_DOT_PX` alongside `text_xs` labels).
const DRAWER_TAB_INDICATOR_DOT_PX: f32 = 6.0;
/// Fixed height in logical pixels of each icon-first Context Drawer plugin tile (`30px` in Row 1 Col 3 4-up grid).
const CONTEXT_TILE_HEIGHT_PX: f32 = 30.0;
/// Width and height in logical pixels of the custom GPUI geometric icon box inside each Context Drawer tile.
const CONTEXT_TILE_ICON_SIZE_PX: f32 = 14.0;
/// Horizontal bar widths in logical pixels for the 3-row `Tickets` checklist icon inside the 14×14 px icon box.
const TICKETS_ICON_BAR_WIDTHS_PX: [f32; 3] = [10.0, 8.0, 9.0];
/// Outer width in logical pixels of the folded-page `Artifacts` document icon inside the 14×14 px icon box.
const DOCUMENT_ICON_WIDTH_PX: f32 = 11.0;
/// Outer height in logical pixels of the folded-page `Artifacts` document icon inside the 14×14 px icon box.
const DOCUMENT_ICON_HEIGHT_PX: f32 = 13.0;
/// Corner fold size in logical pixels for the top-right dog-ear of the `DocumentPage` icon.
const DOCUMENT_ICON_FOLD_SIZE_PX: f32 = 4.0;
/// Horizontal line widths in logical pixels for the 2-line `Artifacts` document icon inside the 9 px page interior.
const DOCUMENT_ICON_LINE_WIDTHS_PX: [f32; 2] = [6.0, 4.0];
/// Vertical bar heights in logical pixels for the 4-bar `Dictation` audio waveform icon inside the 14×14 px icon box.
const DICTATION_WAVEFORM_BAR_HEIGHTS_PX: [f32; 4] = [6.0, 12.0, 9.0, 5.0];
/// Font size in logical pixels for micro-labels such as the WASM plugin revision badge.
const CONTEXT_MICRO_LABEL_FONT_PX: f32 = 10.5;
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

/// Renders a crisp canonical OwO Mux logo badge with `id` at `size_px` × `size_px`.
pub(super) fn render_product_logo_badge_sized(id: &'static str, size_px: f32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .w(px(size_px))
        .h(px(size_px))
        .rounded_md()
        .overflow_hidden()
        .child(
            img(ImageSource::Image(cached_product_logo_image()))
                .size_full()
                .object_fit(ObjectFit::Contain),
        )
}

/// Renders the crisp `#owo-mux-product-logo` `24×24px` framed OwO emblem for the Row 1 Col 1 Brand Card.
pub(super) fn render_product_logo_badge(colors: ThemeColors) -> Stateful<Div> {
    div()
        .id("owo-mux-product-logo")
        .flex_shrink_0()
        .w(px(PRODUCT_LOGO_SIZE_PX))
        .h(px(PRODUCT_LOGO_SIZE_PX))
        .rounded(px(6.0))
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(gpui::rgba(theme::accent_card_border_rgba(colors)))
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

/// Maps a `ContextPluginStatusDot` to its corresponding theme RGB color.
const fn plugin_status_dot_color(dot: ContextPluginStatusDot, colors: ThemeColors) -> u32 {
    match dot {
        ContextPluginStatusDot::Active => colors.status_running,
        ContextPluginStatusDot::Syncing => colors.border_accent,
        ContextPluginStatusDot::Offline => colors.status_stopped,
        ContextPluginStatusDot::Error => colors.status_error,
    }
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
    let global_discovered_count: usize = if props.active_plugin == ContextPluginId::Artifacts {
        artifact_webview::group_artifacts_by_session(controller, props.artifact_list.items)
            .iter()
            .map(|group| group.items.len())
            .sum()
    } else {
        props.artifacts_count
    };
    let transcripts_count = props.transcripts.transcripts.len();
    let tickets_syncing = props.tickets.is_syncing();
    let tickets_has_error =
        props.tickets.status_error.is_some() || props.tickets.config_error.is_some();
    let artifacts_loading = props.artifact_list.loading_status.is_some();
    let transcripts_loading = props.transcripts.loading;
    let dictation_connected = props.transcripts.status.is_some();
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

    let (footer_left, footer_right): (String, &'static str) =
        if let Some(driver) = coupled_driver.as_ref() {
            let driver_name = driver.driver_label.trim();
            let left = if driver_name.is_empty() {
                "⇄ coupled".to_string()
            } else {
                format!("⇄ coupled: {driver_name}")
            };
            (left, if helper_running { "ready" } else { "idle" })
        } else {
            match &props.active_plugin {
                ContextPluginId::Helper => (
                    "global helper".to_string(),
                    if helper_running { "ready" } else { "idle" },
                ),
                ContextPluginId::Tickets => ("Tickets · synced".to_string(), "⌘B"),
                ContextPluginId::Artifacts => ("Artifacts · local".to_string(), "⌘B"),
                ContextPluginId::Dictation => ("Dictation · ⌘O ×2".to_string(), "⌘B"),
                ContextPluginId::Wasm(_) => ("WASM · sandbox".to_string(), "⌘B"),
            }
        };
    let right_footer = div()
        .id("right-drawer-footer")
        .flex_shrink_0()
        .w_full()
        .h(px(STATUS_BAR_HEIGHT_PX))
        .px_1()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .text_size(px(10.5))
        .text_color(rgb(colors.text_muted))
        .child(div().overflow_hidden().whitespace_nowrap().child(footer_left))
        .child(div().flex_shrink_0().whitespace_nowrap().child(footer_right));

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
                        .border_color(gpui::rgba(right_column_card_border_rgba(
                            is_coupled_browser,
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

/// Geometric icon variant rendered inside each icon-first Context Drawer plugin tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextTileIconKind {
    /// 3-row checklist/issue-list icon (`Tickets`).
    Checklist,
    /// Folded-page document icon (`Artifacts`).
    DocumentPage,
    /// 4-bar audio waveform icon (`Dictation`).
    Waveform,
    /// 4-point spark icon (`Helper`).
    HelperSpark,
    /// 2×2 module grid icon (custom Rust -> WASM plugins).
    ModuleGrid,
}

/// Maps a `ContextPluginId` to its pixel-aligned geometric icon variant.
const fn context_tile_icon_kind(id: &ContextPluginId) -> ContextTileIconKind {
    match id {
        ContextPluginId::Tickets => ContextTileIconKind::Checklist,
        ContextPluginId::Artifacts => ContextTileIconKind::DocumentPage,
        ContextPluginId::Dictation => ContextTileIconKind::Waveform,
        ContextPluginId::Helper => ContextTileIconKind::HelperSpark,
        ContextPluginId::Wasm(_) => ContextTileIconKind::ModuleGrid,
    }
}

/// Resolves the `(icon_color, count_color)` RGB theme pair for an active or inactive Context Drawer tile.
fn context_plugin_tile_colors(selected: bool, colors: ThemeColors) -> (u32, u32) {
    if selected {
        (
            theme::contrasting_accent_ui(colors, colors.bg_surface_active),
            colors.text_primary,
        )
    } else {
        (colors.text_secondary, colors.text_muted)
    }
}

/// Renders the shared 14×14 px 3-row geometric checklist icon (`Tickets` and `OwO Harness`).
pub(super) fn render_checklist_icon(color: u32) -> gpui::Div {
    let mut rows = div()
        .flex_shrink_0()
        .size(px(CONTEXT_TILE_ICON_SIZE_PX))
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(2.0));
    for bar_width in TICKETS_ICON_BAR_WIDTHS_PX {
        rows = rows.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .child(div().flex_shrink_0().size(px(2.0)).bg(rgb(color)))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(bar_width))
                        .h(px(2.0))
                        .rounded(px(1.0))
                        .bg(rgb(color)),
                ),
        );
    }
    rows
}

/// Renders the shared 14×14 px folded-page geometric document icon (`Artifacts`).
pub(super) fn render_document_page_icon(color: u32) -> gpui::Div {
    let mut lines = div()
        .size_full()
        .flex()
        .flex_col()
        .justify_end()
        .px(px(1.5))
        .pt(px(5.0))
        .pb(px(1.5))
        .gap(px(1.5));
    for line_width in DOCUMENT_ICON_LINE_WIDTHS_PX {
        lines = lines.child(
            div()
                .flex_shrink_0()
                .w(px(line_width))
                .h(px(1.5))
                .rounded(px(1.0))
                .bg(rgb(color)),
        );
    }

    div()
        .flex_shrink_0()
        .size(px(CONTEXT_TILE_ICON_SIZE_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .relative()
                .w(px(DOCUMENT_ICON_WIDTH_PX))
                .h(px(DOCUMENT_ICON_HEIGHT_PX))
                .rounded(px(2.0))
                .border_1()
                .border_color(rgb(color))
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .size(px(DOCUMENT_ICON_FOLD_SIZE_PX))
                        .border_l_1()
                        .border_b_1()
                        .border_color(rgb(color)),
                )
                .child(lines),
        )
}

/// Renders the shared 14×14 px 4-bar geometric audio waveform icon (`Dictation` and `OwO Speak`).
pub(super) fn render_waveform_icon(color: u32) -> gpui::Div {
    let mut bars = div()
        .flex_shrink_0()
        .size(px(CONTEXT_TILE_ICON_SIZE_PX))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(2.0));
    for bar_height in DICTATION_WAVEFORM_BAR_HEIGHTS_PX {
        bars = bars.child(
            div()
                .flex_shrink_0()
                .w(px(2.0))
                .h(px(bar_height))
                .rounded_sm()
                .bg(rgb(color)),
        );
    }
    bars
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

/// Renders the 14×14 px geometric 4-point spark icon (`Helper`).
fn render_helper_spark_icon(color: u32) -> gpui::Div {
    div()
        .flex_shrink_0()
        .size(px(CONTEXT_TILE_ICON_SIZE_PX))
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .child(div().w(px(2.0)).h(px(12.0)).rounded(px(1.0)).bg(rgb(color)))
        .child(
            div()
                .absolute()
                .w(px(12.0))
                .h(px(2.0))
                .rounded(px(1.0))
                .bg(rgb(color)),
        )
        .child(
            div()
                .absolute()
                .size(px(6.0))
                .rounded(px(1.5))
                .bg(rgb(color)),
        )
}

/// Renders a crisp 14×14 px pixel-aligned pure-GPUI geometric icon for a Context Drawer plugin tile.
fn render_context_plugin_icon(kind: ContextTileIconKind, color: u32) -> impl IntoElement {
    match kind {
        ContextTileIconKind::Checklist => render_checklist_icon(color),
        ContextTileIconKind::DocumentPage => render_document_page_icon(color),
        ContextTileIconKind::Waveform => render_waveform_icon(color),
        ContextTileIconKind::HelperSpark => render_helper_spark_icon(color),
        ContextTileIconKind::ModuleGrid => render_module_grid_icon(color),
    }
}

/// Renders one uniform icon-first plugin tile button with hover tooltip inside the pinned Context Drawer grid.
fn render_context_plugin_tile(
    tile: &ContextPluginTile,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let element_id = context_plugin_tile_element_id(&tile.id);
    let plugin_id = tile.id.clone();
    let selected = tile.selected;
    let dot_color = tile
        .status_dot
        .map(|dot| plugin_status_dot_color(dot, colors));
    let (icon_color, count_color) = if selected {
        (colors.helper_text, colors.helper_text)
    } else {
        context_plugin_tile_colors(false, colors)
    };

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
        .gap_1p5()
        .bg(if selected {
            gpui::rgba(theme::helper_soft_rgba(colors))
        } else {
            rgb(colors.bg_surface)
        })
        .border_color(if selected {
            gpui::rgba(theme::helper_card_border_rgba(colors))
        } else {
            rgb(colors.border_subtle)
        })
        .hover(|style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(colors.helper_accent))
        })
        .tooltip(simple_tooltip_builder(tile.tooltip.clone(), colors))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_context_plugin(plugin_id.clone(), window, cx);
            }),
        )
        .when_some(dot_color, |el, color| {
            el.child(
                div()
                    .flex_shrink_0()
                    .size(px(DRAWER_TAB_INDICATOR_DOT_PX))
                    .rounded_full()
                    .bg(rgb(color)),
            )
        })
        .child(render_context_plugin_icon(
            context_tile_icon_kind(&tile.id),
            icon_color,
        ))
        .when_some(tile.count, |el, count| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(count_color))
                    .child(format!("{count}")),
            )
        })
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
        DICTATION_WAVEFORM_BAR_HEIGHTS_PX, DOCUMENT_ICON_FOLD_SIZE_PX, DOCUMENT_ICON_HEIGHT_PX,
        DOCUMENT_ICON_LINE_WIDTHS_PX, DOCUMENT_ICON_WIDTH_PX, PRODUCT_LOGO_SIZE_PX, SimpleTooltip,
        TICKETS_ICON_BAR_WIDTHS_PX, cached_product_logo_image, context_plugin_tile_colors,
        context_plugin_tile_element_id, context_tile_icon_kind,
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
            "icon-first Context Drawer tile must use custom geometric GPUI icons instead of Unicode tile.glyph"
        );
        assert!(
            tile_fn.contains("render_context_plugin_icon("),
            "icon-first Context Drawer tile must render a custom geometric GPUI icon"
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
            ContextTileIconKind::Checklist
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Artifacts),
            ContextTileIconKind::DocumentPage
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Dictation),
            ContextTileIconKind::Waveform
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Helper),
            ContextTileIconKind::HelperSpark
        );
        assert_eq!(
            context_tile_icon_kind(&ContextPluginId::Wasm("perf-hud".into())),
            ContextTileIconKind::ModuleGrid
        );

        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            let (selected_icon, selected_count) = context_plugin_tile_colors(true, colors);
            assert_eq!(
                selected_icon,
                theme::contrasting_accent_ui(colors, colors.bg_surface_active)
            );
            assert_eq!(selected_count, colors.text_primary);
            assert!(
                theme::wcag_contrast_ratio(
                    theme::rgb_from_u32(selected_icon),
                    theme::rgb_from_u32(colors.bg_surface_active),
                ) >= 3.0,
                "{preset:?} selected plugin tile icon contrast < 3.0:1"
            );
            assert_eq!(
                context_plugin_tile_colors(false, colors),
                (colors.text_secondary, colors.text_muted)
            );
        }

        const {
            assert!(CONTEXT_TILE_HEIGHT_PX == 30.0);
            assert!(CONTEXT_TILE_ICON_SIZE_PX == 14.0);
        }
        assert!(
            TICKETS_ICON_BAR_WIDTHS_PX
                .iter()
                .all(|&w| 2.0 + 2.0 + w <= CONTEXT_TILE_ICON_SIZE_PX)
        );
        assert!(
            DICTATION_WAVEFORM_BAR_HEIGHTS_PX
                .iter()
                .all(|&h| h > 0.0 && h <= CONTEXT_TILE_ICON_SIZE_PX)
        );
        const {
            assert!(DOCUMENT_ICON_WIDTH_PX == 11.0);
            assert!(DOCUMENT_ICON_HEIGHT_PX == 13.0);
            assert!(DOCUMENT_ICON_FOLD_SIZE_PX == 4.0);
            assert!(DOCUMENT_ICON_WIDTH_PX <= CONTEXT_TILE_ICON_SIZE_PX);
            assert!(DOCUMENT_ICON_HEIGHT_PX <= CONTEXT_TILE_ICON_SIZE_PX);
        }
        assert!(
            DOCUMENT_ICON_LINE_WIDTHS_PX
                .iter()
                .all(|&w| w > 0.0 && w <= DOCUMENT_ICON_WIDTH_PX - 2.0)
        );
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
}
