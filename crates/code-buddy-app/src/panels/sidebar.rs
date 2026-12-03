use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use code_buddy_core::{
    CockpitController, ContextUsageLevel, Host, HostId, HostKind, PanelSlot, SessionId,
    SessionStatus, SidebarMode, ThemeColors,
};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, ImageSource, MouseButton,
    SharedString, Window, canvas, div, img, prelude::*, pulsating_between, px, rgb, rgba,
};

use crate::buddy_sprites::BUDDY_SPRITE_LOGICAL_PX;
use crate::cockpit_shell::CockpitShell;
use crate::panels::buddies_sliver::{
    render_condensed_sidebar_footer_controls, render_sidebar_footer_controls,
    resolve_buddy_sprite_source,
};
use crate::panels::{
    BuddiesSliverState, context_usage_color, simple_tooltip_builder, status_color,
};
use crate::sidebar_rename::InlineSessionRename;
use crate::theme::{self, session_status_label};

/// Maximum width in logical pixels of the inline remote Host badge on a Sidebar Session row (56 px fits short aliases like `devbox` without starving the title column).
const HOST_BADGE_MAX_WIDTH_PX: f32 = 56.0;
/// Logical width in pixels of the inline Session rename caret indicator.
const INLINE_RENAME_CARET_WIDTH_PX: f32 = 1.5;
/// Logical height in pixels of the inline Session rename caret indicator (matches `text_sm`).
const INLINE_RENAME_CARET_HEIGHT_PX: f32 = 14.0;
/// Mouse click count threshold that triggers inline Session rename on a Sidebar row.
const DOUBLE_CLICK_COUNT: usize = 2;
/// Maximum number of plain inline status/telemetry segments rendered on one Sidebar Session row (`status`, `%`, `⚡N`).
const MAX_SIDEBAR_SUBTITLE_SEGMENTS: usize = 3;
/// Middle-dot separator placed between plain Sidebar Session subtitle segments.
const SIDEBAR_META_SEPARATOR: &str = "·";
/// Outer logical size in pixels of the inline Sidebar Buddy button, reserving `SIDEBAR_BUDDY_BORDER_PX` per edge so hover accent borders never shift or shrink the 32×32 Retina sprite.
const SIDEBAR_BUDDY_BUTTON_SIZE_PX: f32 =
    BUDDY_SPRITE_LOGICAL_PX + 2.0 * theme::SIDEBAR_BUDDY_BORDER_PX;
/// Transparent RGBA hex value used for the reserved idle border on inline Sidebar Buddy buttons.
const TRANSPARENT_RGBA: u32 = 0x0000_0000;
/// Hover tooltip copy explaining that clicking a Session's Buddy sprite opens the character picker.
const BUDDY_SPRITE_TOOLTIP: &str = "Click to change icon";
/// Minimum vertical pointer travel in logical pixels before a Sidebar Session press promotes into a reorder drag (`PROG-051`).
pub(crate) const SESSION_DRAG_THRESHOLD_PX: f32 = 5.0;
/// Logical height in pixels of the horizontal accent drop-insertion indicator rendered between Sidebar items while dragging.
const DROP_INDICATOR_HEIGHT_PX: f32 = 2.0;
/// Vertical outset in logical pixels centering the `2 px` drop bar inside inter-item gaps without shifting row layout.
const DROP_INDICATOR_OUTSET_PX: f32 = 3.0;
/// Dimmed opacity applied to the dragged Session row or Condensed tile while drag-reordering is active.
const DRAGGED_SESSION_OPACITY: f32 = 0.55;

/// Vertical window-coordinate span of one rendered Sidebar Session row or Condensed icon tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SidebarItemSpan {
    /// Session displayed at this visual slot.
    pub session_id: SessionId,
    /// Top edge of the rendered item in logical window pixels.
    pub top_y_px: f32,
    /// Bottom edge of the rendered item in logical window pixels.
    pub bottom_y_px: f32,
}

/// Pure drag-reorder state machine shared by both Expanded rows and Condensed icon tiles (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SessionDragReorderState {
    /// Identifier of the Session being pressed or dragged.
    pub dragged_session_id: SessionId,
    /// Zero-based index of `dragged_session_id` in `controller.sessions()` when the press began.
    pub source_index: usize,
    /// Vertical window coordinate in logical pixels where the left mouse button was pressed.
    pub press_y_px: f32,
    /// Latest vertical window coordinate in logical pixels observed during pointer motion.
    pub current_y_px: f32,
    /// `true` once vertical travel reaches `SESSION_DRAG_THRESHOLD_PX` (`>= 5.0 px`).
    pub is_dragging: bool,
    /// Computed insertion boundary (`0..=session_count`) rendered as a `2 px` accent bar while dragging.
    pub drop_slot_index: usize,
}

impl SessionDragReorderState {
    /// Arms a potential Session drag-reorder interaction from a left mouse-down at `press_y_px`,
    /// returning `None` if `press_y_px` is non-finite.
    pub fn begin(session_id: SessionId, source_index: usize, press_y_px: f32) -> Option<Self> {
        if !press_y_px.is_finite() {
            return None;
        }
        Some(Self {
            dragged_session_id: session_id,
            source_index,
            press_y_px,
            current_y_px: press_y_px,
            is_dragging: false,
            drop_slot_index: source_index,
        })
    }

    /// Updates pointer position and activates dragging once travel reaches `SESSION_DRAG_THRESHOLD_PX`.
    ///
    /// Returns `true` only when visible drag state changed (activation or `drop_slot_index` change)
    /// so callers avoid redundant GPUI repaints.
    pub fn update_pointer(
        &mut self,
        pointer_y_px: f32,
        spans: &[SidebarItemSpan],
        session_count: usize,
    ) -> bool {
        if !pointer_y_px.is_finite() {
            return false;
        }
        self.current_y_px = pointer_y_px;
        let was_dragging = self.is_dragging;
        let previous_slot = self.drop_slot_index;
        if !self.is_dragging && (pointer_y_px - self.press_y_px).abs() >= SESSION_DRAG_THRESHOLD_PX
        {
            self.is_dragging = true;
        }
        if self.is_dragging {
            self.drop_slot_index =
                compute_drop_slot_index(pointer_y_px, spans, session_count, self.source_index);
        }
        (!was_dragging && self.is_dragging)
            || (self.is_dragging && self.drop_slot_index != previous_slot)
    }

    /// Resolves the final `reorder_session` target index on mouse-up, returning `None` when dragging
    /// never activated or the drop lands in a no-op slot adjacent to `current_source_index`.
    pub fn target_index_for_drop(
        &self,
        current_source_index: usize,
        session_count: usize,
    ) -> Option<usize> {
        if !self.is_dragging {
            return None;
        }
        drop_slot_to_target_index(current_source_index, self.drop_slot_index, session_count)
    }
}

/// Computes the insertion boundary (`0..=session_count`) from vertical pointer position against rendered item midpoints.
pub(crate) fn compute_drop_slot_index(
    pointer_y_px: f32,
    spans: &[SidebarItemSpan],
    session_count: usize,
    fallback_slot: usize,
) -> usize {
    if session_count == 0 || !pointer_y_px.is_finite() {
        return 0;
    }
    let mut saw_valid_span = false;
    for (index, span) in spans.iter().take(session_count).enumerate() {
        if !span.top_y_px.is_finite()
            || !span.bottom_y_px.is_finite()
            || span.bottom_y_px <= span.top_y_px
        {
            continue;
        }
        saw_valid_span = true;
        let midpoint_y = (span.top_y_px + span.bottom_y_px) * 0.5;
        if pointer_y_px < midpoint_y {
            return index;
        }
    }
    if saw_valid_span {
        spans.len().min(session_count)
    } else {
        fallback_slot.min(session_count)
    }
}

/// Converts a visual boundary `drop_slot_index` (`0..=session_count`) into the post-removal `target_index`
/// passed to `CockpitController::reorder_session`, returning `None` on no-op or invalid bounds.
pub(crate) fn drop_slot_to_target_index(
    source_index: usize,
    drop_slot_index: usize,
    session_count: usize,
) -> Option<usize> {
    if session_count <= 1 || source_index >= session_count {
        return None;
    }
    let clamped_slot = drop_slot_index.min(session_count);
    if clamped_slot == source_index || clamped_slot == source_index.saturating_add(1) {
        return None;
    }
    let target = if clamped_slot > source_index {
        clamped_slot - 1
    } else {
        clamped_slot
    };
    Some(target.min(session_count - 1))
}

/// Edge of a Sidebar item where the `2 px` horizontal drop-insertion bar attaches without shifting layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropBarEdge {
    /// Horizontal bar anchored just above the top edge of the item.
    Top,
    /// Horizontal bar anchored just below the bottom edge of the last item.
    Bottom,
}

/// Renders a non-layout-shifting `2 px` accent drop-insertion bar anchored to `edge` (`RULE-027`).
fn render_drop_insertion_bar(edge: DropBarEdge, colors: ThemeColors) -> AnyElement {
    let base = div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(DROP_INDICATOR_HEIGHT_PX))
        .rounded_full()
        .bg(rgb(colors.border_accent));
    match edge {
        DropBarEdge::Top => base.top(px(-DROP_INDICATOR_OUTSET_PX)).into_any_element(),
        DropBarEdge::Bottom => base
            .bottom(px(-DROP_INDICATOR_OUTSET_PX))
            .into_any_element(),
    }
}

/// Records the exact window-coordinate vertical span of Sidebar item `index` during GPUI `prepaint`
/// without inserting a hitbox or blocking pointer/hover interactions.
fn render_item_span_recorder(
    index: usize,
    session_id: SessionId,
    item_spans: Rc<RefCell<Vec<SidebarItemSpan>>>,
) -> AnyElement {
    canvas(
        move |bounds, _window, _cx| {
            let mut spans = item_spans.borrow_mut();
            if let Some(slot) = spans.get_mut(index) {
                *slot = SidebarItemSpan {
                    session_id,
                    top_y_px: f32::from(bounds.origin.y),
                    bottom_y_px: f32::from(bounds.bottom()),
                };
            }
        },
        |_bounds, (), _window, _cx| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Action triggered when clicking a single-action pill in the bottom-left Sidebar shortcut strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutStripAction {
    /// Spawns a new local Session (`Cmd+N`).
    NewSession,
    /// Toggles the unified collapsible right drawer (`Cmd+B`).
    ToggleRightDrawer,
    /// Toggles the Cmd+K fuzzy search & command palette (`Cmd+K`).
    ToggleCommandPalette,
}

/// Data-driven definition for one interactive hover-tooltip pill in the bottom-left Sidebar shortcut strip (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShortcutStripItem {
    /// Stable GPUI element identifier used for hover and tooltip state tracking.
    id: &'static str,
    /// Compact macOS shortcut glyph label displayed inside the pill.
    key_label: &'static str,
    /// Plain-English tooltip description shown on hover.
    tooltip: &'static str,
    /// Highlights the primary Session navigation hint (`⌘↑↓`) above secondary pills.
    highlighted: bool,
    /// Click action for single-action shortcuts (`⌘N`, `⌘B`); `None` for directional pairs (`⌘↑↓`).
    action: Option<ShortcutStripAction>,
}

/// Single source of truth for the bottom-left Sidebar shortcut strip pills and hover tooltips.
const SHORTCUT_STRIP_ITEMS: [ShortcutStripItem; 4] = [
    ShortcutStripItem {
        id: "sidebar-shortcut-switch-sessions",
        key_label: "⌘↑↓",
        tooltip: "Switch between Sessions",
        highlighted: true,
        action: None,
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-new-session",
        key_label: "⌘N",
        tooltip: "New Session",
        highlighted: false,
        action: Some(ShortcutStripAction::NewSession),
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-toggle-right-panel",
        key_label: "⌘B",
        tooltip: "Toggle right panel (Tickets / Artifacts)",
        highlighted: false,
        action: Some(ShortcutStripAction::ToggleRightDrawer),
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-command-palette",
        key_label: "⌘K",
        tooltip: "Command Palette (Sessions, Files, Tickets, Actions)",
        highlighted: false,
        action: Some(ShortcutStripAction::ToggleCommandPalette),
    },
];

/// Maps a `SessionStatus` to its plain Sidebar subtitle foreground color.
const fn session_status_text_color(status: SessionStatus, colors: ThemeColors) -> u32 {
    match status {
        SessionStatus::Running => colors.text_secondary,
        SessionStatus::NeedsAttention => colors.status_attention,
        SessionStatus::Stopped => colors.text_muted,
        SessionStatus::Error => colors.status_error,
    }
}

/// Flattens whitespace on a pre-truncated `BuddyViewState.note` into a single clean line, returning `None` if blank.
fn normalize_sidebar_note(note: &str) -> Option<String> {
    let normalized = note.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty()).then_some(normalized)
}

/// Single plain unbordered text segment inside a Sidebar Session row subtitle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SidebarMetaSegment {
    /// Plain lowercase or compact telemetry text rendered without borders.
    text: SharedString,
    /// Theme RGB hex color for `text`.
    color: u32,
}

/// Pure view model for one launch pill inside the horizontally scrollable Sidebar Host carousel.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostCarouselItem {
    /// Target Host identifier spawned when this pill is clicked.
    host_id: HostId,
    /// Stable GPUI element identifier (`new-host-session-<host_id>`).
    element_id: String,
    /// Compact pill copy (`+ <host_id>`).
    label: String,
    /// Plain-English hover tooltip naming the target Host label and transport.
    tooltip: String,
}

/// Projects all registered Hosts into the Sidebar Host carousel order: remote SSH Hosts first
/// (in registration order), followed by all non-remote Hosts so every configured Host is one click away.
fn build_host_carousel_items(hosts: &[Host]) -> Vec<HostCarouselItem> {
    let to_item = |host: &Host| {
        let tooltip = match &host.kind {
            HostKind::Local => format!("New local Session on {}", host.label),
            HostKind::RemoteSsh { .. } => format!("New SSH Session on {}", host.label),
        };
        HostCarouselItem {
            host_id: host.id.clone(),
            element_id: format!("new-host-session-{}", host.id),
            label: format!("+ {}", host.id),
            tooltip,
        }
    };
    hosts
        .iter()
        .filter(|host| matches!(host.kind, HostKind::RemoteSsh { .. }))
        .chain(
            hosts
                .iter()
                .filter(|host| !matches!(host.kind, HostKind::RemoteSsh { .. })),
        )
        .map(to_item)
        .collect()
}

/// Resolves the target Host for the static blue `+` button: the active Session's Host when registered,
/// otherwise the default (local) Host.
pub(crate) fn resolve_default_spawn_host(controller: &CockpitController) -> Option<HostId> {
    if let Some(active_id) = controller.active_session_id()
        && let Some(session) = controller.session(active_id)
        && controller
            .hosts()
            .iter()
            .any(|host| host.id == session.host_id)
    {
        return Some(session.host_id.clone());
    }
    controller
        .hosts()
        .iter()
        .find(|host| matches!(host.kind, HostKind::Local))
        .or_else(|| controller.hosts().first())
        .map(|host| host.id.clone())
}

/// Formats the hover tooltip for the static blue `+` button targeting `default_host`, appending `(⌘N)`
/// only when targeting the local Host (since `⌘N` always spawns locally).
fn format_quick_new_session_tooltip(
    default_host: Option<&HostId>,
    targets_local_host: bool,
) -> String {
    match (default_host, targets_local_host) {
        (Some(host_id), true) => format!("New Session on {host_id} (⌘N)"),
        (Some(host_id), false) => format!("New Session on {host_id}"),
        (None, _) => "New Session (⌘N)".to_string(),
    }
}

/// Returns `true` when `default_host` resolves to a registered local Host (matching `⌘N` behavior).
fn is_local_host_target(controller: &CockpitController, default_host: Option<&HostId>) -> bool {
    default_host.is_some_and(|host_id| {
        controller
            .hosts()
            .iter()
            .any(|host| &host.id == host_id && matches!(host.kind, HostKind::Local))
    })
}

/// Pure view model for the plain unbordered status, telemetry, and optional Buddy note beneath a Sidebar Session title.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SidebarRowSubtitle {
    /// Ordered status and `·`-separated inline telemetry segments (`working`, `42%`, `⚡2`).
    segments: Vec<SidebarMetaSegment>,
    /// Optional single-line pre-truncated Buddy status note rendered beneath `segments`.
    note: Option<String>,
}

/// Projects plain status text, compact telemetry segments, and a normalized pre-truncated Buddy note for one Sidebar Session row.
fn build_sidebar_row_subtitle(
    status: SessionStatus,
    context_used_percent: Option<u8>,
    active_subagents: Option<u16>,
    buddy_note: Option<&str>,
    colors: ThemeColors,
) -> SidebarRowSubtitle {
    let mut segments = Vec::with_capacity(MAX_SIDEBAR_SUBTITLE_SEGMENTS);
    if let Some(label) = session_status_label(status) {
        segments.push(SidebarMetaSegment {
            text: SharedString::new_static(label),
            color: session_status_text_color(status, colors),
        });
    }
    if let Some(percent) = context_used_percent {
        segments.push(SidebarMetaSegment {
            text: SharedString::from(format!("{percent}%")),
            color: context_usage_color(ContextUsageLevel::from_percent(percent), colors),
        });
    }
    if let Some(subagent_count) = active_subagents.filter(|&count| count > 0) {
        segments.push(SidebarMetaSegment {
            text: SharedString::from(format!("⚡{subagent_count}")),
            color: colors.border_accent,
        });
    }
    let note = buddy_note.and_then(normalize_sidebar_note);
    SidebarRowSubtitle { segments, note }
}

/// Formats the clickable Sidebar unread attention pill copy (`"{N} waiting"`).
fn format_unread_attention_label(unread_count: usize) -> String {
    format!("{unread_count} waiting")
}

/// Shared border highlight and background RGB colors for Expanded Sidebar rows and Condensed rail tiles (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionItemPalette {
    /// Highlight border RGB hex color, or `None` when idle so Condensed tiles keep a transparent 2 px border.
    border_color: Option<u32>,
    /// Background RGB fill color for the Session row or Condensed tile.
    bg_color: u32,
}

/// Resolves border and background colors for a Session item across both Expanded and Condensed Sidebar modes (`RULE-027`).
///
/// Prioritizes `Error` (red) and `NeedsAttention`/`unread_attention` (`status_attention`) borders
/// ahead of active/picker accent borders so attention and error cues remain unmistakable even on the active Session.
const fn resolve_session_item_palette(
    is_active: bool,
    unread_attention: bool,
    status: SessionStatus,
    is_picker_target: bool,
    colors: ThemeColors,
) -> SessionItemPalette {
    let needs_attention = unread_attention || matches!(status, SessionStatus::NeedsAttention);
    let border_color = if matches!(status, SessionStatus::Error) {
        Some(colors.status_error)
    } else if needs_attention {
        Some(colors.status_attention)
    } else if is_active || is_picker_target {
        Some(colors.border_accent)
    } else {
        None
    };
    let bg_color = if is_active {
        colors.bg_surface_active
    } else {
        colors.bg_panel
    };
    SessionItemPalette {
        border_color,
        bg_color,
    }
}

/// Formats the rich hover tooltip for a Condensed rail Session tile by reusing `build_sidebar_row_subtitle`
/// and `SIDEBAR_META_SEPARATOR` so plain status and telemetry copy live in one function (`RULE-027`).
fn format_condensed_session_tooltip(
    title: &str,
    status: SessionStatus,
    host_id: &str,
    context_used_percent: Option<u8>,
    active_subagents: Option<u16>,
    colors: ThemeColors,
) -> String {
    let subtitle =
        build_sidebar_row_subtitle(status, context_used_percent, active_subagents, None, colors);
    let mut parts: Vec<&str> = Vec::with_capacity(subtitle.segments.len() + 1);
    let mut segments = subtitle.segments.iter().map(|seg| seg.text.as_ref());
    if session_status_label(status).is_some()
        && let Some(status_segment) = segments.next()
    {
        parts.push(status_segment);
    }
    parts.push(host_id);
    parts.extend(segments);
    let separator = format!(" {SIDEBAR_META_SEPARATOR} ");
    format!("{title}\n{}", parts.join(&separator))
}

/// Renders the themed Left Sidebar header mode-toggle button (`›` or `‹`) with paired hover state and tooltip (`RULE-027`).
fn render_sidebar_mode_toggle_button(
    id: &'static str,
    glyph: &'static str,
    tooltip: &'static str,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    div()
        .id(id)
        .px_1p5()
        .py_1()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .tooltip(simple_tooltip_builder(tooltip, colors))
        .cursor_pointer()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors.text_secondary))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.toggle_sidebar_condensed(window, cx);
            }),
        )
        .child(glyph)
}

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

/// Renders an animated Fitness Frenzy Buddy sprite at exact 1:1 Retina pixel scale with a corner status dot,
/// a distinct accent hover affordance + `"Click to change icon"` tooltip, and click handler opening or toggling the floating Buddy character picker.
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
        .flex()
        .items_center()
        .justify_center()
        .size(px(SIDEBAR_BUDDY_BUTTON_SIZE_PX))
        .rounded_md()
        .cursor_pointer()
        .border(px(theme::SIDEBAR_BUDDY_BORDER_PX))
        .border_color(if is_picker_target {
            rgb(colors.border_accent)
        } else {
            rgba(TRANSPARENT_RGBA)
        })
        .when(is_picker_target, |el| el.bg(rgb(colors.bg_surface_active)))
        .hover(|style| {
            style
                .border_color(rgb(colors.border_accent))
                .bg(rgb(colors.bg_surface_active))
        })
        .tooltip(simple_tooltip_builder(BUDDY_SPRITE_TOOLTIP, colors))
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

/// Renders crisp unbordered small status + `·`-separated telemetry text and an optional pre-truncated Buddy note beneath a Sidebar Session title.
fn render_sidebar_row_subtitle(subtitle: SidebarRowSubtitle, colors: ThemeColors) -> AnyElement {
    let mut container = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(px(theme::SIDEBAR_META_FONT_PX))
        .line_height(px(theme::SIDEBAR_META_LINE_HEIGHT_PX));
    if !subtitle.segments.is_empty() {
        let mut status_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_1()
            .w_full()
            .min_w_0();
        for (i, segment) in subtitle.segments.into_iter().enumerate() {
            if i > 0 {
                status_row = status_row.child(
                    div()
                        .text_color(rgb(colors.text_muted))
                        .child(SIDEBAR_META_SEPARATOR),
                );
            }
            status_row = status_row.child(div().text_color(rgb(segment.color)).child(segment.text));
        }
        container = container.child(status_row);
    }
    if let Some(note) = subtitle.note {
        container = container.child(
            div()
                .w_full()
                .overflow_hidden()
                .text_color(rgb(colors.text_secondary))
                .child(note),
        );
    }
    container.into_any_element()
}

/// Renders the bottom-left Sidebar shortcut strip from `SHORTCUT_STRIP_ITEMS` with themed hover tooltips and clickable single-action pills (`RULE-027`).
fn render_shortcut_strip(
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let mut strip = div()
        .flex_shrink_0()
        .px_2p5()
        .py_1p5()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .items_center()
        .gap_1p5();

    for item in SHORTCUT_STRIP_ITEMS {
        let mut pill = div()
            .id(item.id)
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .border_1()
            .text_xs()
            .tooltip(simple_tooltip_builder(item.tooltip, colors));

        pill = if item.highlighted {
            pill.bg(rgb(colors.bg_surface_active))
                .border_color(rgb(colors.border_accent))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        } else {
            pill.bg(rgb(colors.bg_surface))
                .border_color(rgb(colors.border_subtle))
                .text_color(rgb(colors.text_secondary))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                        .text_color(rgb(colors.text_primary))
                })
        };

        if let Some(action) = item.action {
            pill = pill.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    match action {
                        ShortcutStripAction::NewSession => shell.spawn_new_session(window, cx),
                        ShortcutStripAction::ToggleRightDrawer => {
                            shell.toggle_right_drawer(window, cx);
                        }
                        ShortcutStripAction::ToggleCommandPalette => {
                            shell.toggle_command_palette(window, cx);
                        }
                    }
                }),
            );
        }

        strip = strip.child(pill.child(item.key_label));
    }

    strip
}

/// Renders the compact 60 px Condensed icon-only Sessions rail with a clean header expand toggle,
/// dedicated blue `+` launch strip, centered 44×44 Buddy tiles with rich hover tooltips, and Reload footer.
#[allow(clippy::too_many_arguments)]
fn render_condensed_sidebar_panel(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    active_picker_session_id: Option<SessionId>,
    active_drag: Option<SessionDragReorderState>,
    item_spans: &Rc<RefCell<Vec<SidebarItemSpan>>>,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let active_visual_drag = active_drag.filter(|drag| drag.is_dragging);
    let default_spawn_host = resolve_default_spawn_host(controller);
    let quick_new_tooltip = format_quick_new_session_tooltip(
        default_spawn_host.as_ref(),
        is_local_host_target(controller, default_spawn_host.as_ref()),
    );
    let buddies_visible = controller.is_panel_visible(PanelSlot::BuddiesSliver);
    let projected_buddies = if buddies_visible {
        buddies_state.controller.project_buddies(controller, now_ms)
    } else {
        Vec::new()
    };

    let mut session_list = div()
        .id("sidebar-session-list")
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap_1p5()
        .py_2()
        .px_1()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll();

    for (index, session) in sessions.iter().enumerate() {
        let is_active = active_id == Some(session.id);
        let session_id = session.id;
        let is_picker_target = active_picker_session_id == Some(session_id);
        let is_dragged_item =
            active_visual_drag.is_some_and(|drag| drag.dragged_session_id == session_id);
        let show_drop_before = active_visual_drag.is_some_and(|drag| drag.drop_slot_index == index);
        let show_drop_after = active_visual_drag.is_some_and(|drag| {
            index + 1 == sessions.len() && drag.drop_slot_index >= sessions.len()
        });
        let palette = resolve_session_item_palette(
            is_active,
            session.unread_attention,
            session.status,
            is_picker_target,
            colors,
        );

        let matching_buddy = projected_buddies
            .get(index)
            .filter(|buddy| buddy.session_id == session_id);

        let tile_content: AnyElement = if let Some(buddy) = matching_buddy {
            let sprite_source = resolve_buddy_sprite_source(buddy, &mut buddies_state.sprites);
            let sprite_element = match sprite_source {
                Some(source) => img(source)
                    .size(px(BUDDY_SPRITE_LOGICAL_PX))
                    .into_any_element(),
                None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
            };
            div()
                .relative()
                .size(px(BUDDY_SPRITE_LOGICAL_PX))
                .flex()
                .items_center()
                .justify_center()
                .child(sprite_element)
                .child(render_buddy_status_dot(
                    session_id,
                    session.status,
                    palette.bg_color,
                    colors,
                ))
                .into_any_element()
        } else {
            render_status_ring(session_id, session.status, colors)
        };

        let tooltip = format_condensed_session_tooltip(
            &session.title,
            session.status,
            session.host_id.as_str(),
            session.telemetry.context_used_percent,
            session.telemetry.active_subagents,
            colors,
        );

        let mut tile = div()
            .id(SharedString::from(format!(
                "sidebar-session-{}",
                session_id.raw()
            )))
            .relative()
            .flex_shrink_0()
            .size(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
            .rounded_md()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .border_2()
            .bg(rgb(palette.bg_color))
            .when(is_dragged_item, |el| el.opacity(DRAGGED_SESSION_OPACITY))
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .tooltip(simple_tooltip_builder(tooltip, colors))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    shell.handle_sidebar_session_mouse_down(
                        session_id,
                        index,
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    shell.open_sidebar_context_menu(session_id, event.position, window, cx);
                }),
            )
            .child(render_item_span_recorder(
                index,
                session_id,
                Rc::clone(item_spans),
            ))
            .child(tile_content)
            .when(show_drop_before, |el| {
                el.child(render_drop_insertion_bar(DropBarEdge::Top, colors))
            })
            .when(show_drop_after, |el| {
                el.child(render_drop_insertion_bar(DropBarEdge::Bottom, colors))
            });

        tile = match palette.border_color {
            Some(hex) => tile.border_color(rgb(hex)),
            None => tile.border_color(rgba(TRANSPARENT_RGBA)),
        };

        session_list = session_list.child(tile);
    }

    for evicted in buddies_state.sprites.drain_droppable_custom_images() {
        cx.drop_image(evicted, Some(window));
    }

    if sessions.is_empty() {
        session_list = session_list.child(
            div()
                .id("condensed-empty-new-session")
                .flex_shrink_0()
                .size(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .tooltip(simple_tooltip_builder(
                    "No active Sessions — click to start (⌘N)",
                    colors,
                ))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_secondary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.spawn_new_session(window, cx);
                    }),
                )
                .child("+"),
        );
    }

    let footer_controls = render_condensed_sidebar_footer_controls(controller, colors, cx);
    let accent_foreground = theme::contrasting_foreground_for_bg(colors.accent_primary);

    div()
        .flex_shrink_0()
        .w(px(theme::SIDEBAR_CONDENSED_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .bg(rgb(colors.bg_panel))
        .border_r_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                .px_1()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_center()
                .child(render_sidebar_mode_toggle_button(
                    "sidebar-expand-button",
                    "›",
                    "Expand Sidebar (⌘\\)",
                    colors,
                    cx,
                )),
        )
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("condensed-new-session-button")
                        .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(colors.accent_primary))
                        .border_1()
                        .border_color(rgb(colors.accent_primary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.accent_primary_hover))
                                .border_color(rgb(colors.accent_primary_hover))
                        })
                        .tooltip(simple_tooltip_builder(quick_new_tooltip, colors))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(accent_foreground))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.spawn_new_session_on_active_or_default_host(window, cx);
                            }),
                        )
                        .child("+"),
                ),
        )
        .child(session_list)
        .child(footer_controls)
}

/// Renders the Left Sidebar Panel in either `Expanded` (`264 px`) or `Condensed` (`60 px` icon rail) mode.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_sidebar_panel(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    sidebar_mode: SidebarMode,
    active_rename: Option<&InlineSessionRename>,
    active_picker_session_id: Option<SessionId>,
    active_drag: Option<SessionDragReorderState>,
    item_spans: &Rc<RefCell<Vec<SidebarItemSpan>>>,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    {
        let mut spans = item_spans.borrow_mut();
        spans.clear();
        spans.resize(
            controller.sessions().len(),
            SidebarItemSpan {
                session_id: SessionId::new(0),
                top_y_px: 0.0,
                bottom_y_px: 0.0,
            },
        );
    }

    if sidebar_mode == SidebarMode::Condensed {
        return render_condensed_sidebar_panel(
            controller,
            buddies_state,
            active_picker_session_id,
            active_drag,
            item_spans,
            now_ms,
            colors,
            window,
            cx,
        )
        .into_any_element();
    }
    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let active_visual_drag = active_drag.filter(|drag| drag.is_dragging);
    let unread_count = controller.unread_attention_count();
    let buddies_visible = controller.is_panel_visible(PanelSlot::BuddiesSliver);
    let projected_buddies = if buddies_visible {
        buddies_state.controller.project_buddies(controller, now_ms)
    } else {
        Vec::new()
    };
    let hosts = controller.hosts();
    let has_remote_hosts = hosts
        .iter()
        .any(|host| matches!(host.kind, HostKind::RemoteSsh { .. }));
    let host_carousel_items = build_host_carousel_items(hosts);
    let default_spawn_host = resolve_default_spawn_host(controller);
    let quick_new_tooltip = format_quick_new_session_tooltip(
        default_spawn_host.as_ref(),
        is_local_host_target(controller, default_spawn_host.as_ref()),
    );
    let accent_foreground = theme::contrasting_foreground_for_bg(colors.accent_primary);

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
        let session_host = hosts.iter().find(|host| host.id == session.host_id);
        let host_is_remote =
            session_host.is_some_and(|host| matches!(host.kind, HostKind::RemoteSsh { .. }));
        let host_badge = session.host_id.to_string();

        let palette = resolve_session_item_palette(
            is_active,
            session.unread_attention,
            session.status,
            false,
            colors,
        );
        let row_border_color = palette.border_color.unwrap_or(colors.bg_panel);
        let row_bg_hex = palette.bg_color;

        let title_color = if session.status == SessionStatus::Stopped {
            colors.text_muted
        } else {
            colors.text_primary
        };

        let matching_buddy = projected_buddies
            .get(index)
            .filter(|buddy| buddy.session_id == session_id);

        let leading_indicator = if let Some(buddy) = matching_buddy {
            let sprite_source = resolve_buddy_sprite_source(buddy, &mut buddies_state.sprites);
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

        let buddy_note = matching_buddy.and_then(|buddy| buddy.note.as_deref());
        let subtitle = build_sidebar_row_subtitle(
            session.status,
            session.telemetry.context_used_percent,
            session.telemetry.active_subagents,
            buddy_note,
            colors,
        );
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

        let title_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(title_element)
            .child(render_sidebar_row_subtitle(subtitle, colors));

        let is_dragged_item =
            active_visual_drag.is_some_and(|drag| drag.dragged_session_id == session_id);
        let show_drop_before = active_visual_drag.is_some_and(|drag| drag.drop_slot_index == index);
        let show_drop_after = active_visual_drag.is_some_and(|drag| {
            index + 1 == sessions.len() && drag.drop_slot_index >= sessions.len()
        });

        let row = div()
            .id(SharedString::from(format!(
                "sidebar-session-{}",
                session_id.raw()
            )))
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px_2()
            .when(matching_buddy.is_some(), |el| el.py_0p5())
            .when(matching_buddy.is_none(), |el| el.py_1p5())
            .rounded_md()
            .cursor_pointer()
            .border_2()
            .border_color(rgb(row_border_color))
            .bg(rgb(row_bg_hex))
            .when(is_dragged_item, |el| el.opacity(DRAGGED_SESSION_OPACITY))
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= DOUBLE_CLICK_COUNT {
                        shell.start_session_rename(session_id, window, cx);
                    } else {
                        shell.handle_sidebar_session_mouse_down(
                            session_id,
                            index,
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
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
            .child(render_item_span_recorder(
                index,
                session_id,
                Rc::clone(item_spans),
            ))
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
                    .when(has_remote_hosts, |el| {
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
            )
            .when(show_drop_before, |el| {
                el.child(render_drop_insertion_bar(DropBarEdge::Top, colors))
            })
            .when(show_drop_after, |el| {
                el.child(render_drop_insertion_bar(DropBarEdge::Bottom, colors))
            });

        session_list = session_list.child(row);
    }

    for evicted in buddies_state.sprites.drain_droppable_custom_images() {
        cx.drop_image(evicted, Some(window));
    }

    if sessions.is_empty() {
        session_list = session_list.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child("No active Sessions. Press ⌘N or click +."),
        );
    }

    let footer_controls = render_sidebar_footer_controls(colors, cx);

    let mut host_carousel_row = div()
        .id("sidebar-host-carousel")
        .flex_1()
        .min_w_0()
        .overflow_x_scroll()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5();
    for item in host_carousel_items {
        let host_id = item.host_id;
        let element_id = SharedString::from(item.element_id);
        host_carousel_row = host_carousel_row.child(
            div()
                .id(element_id)
                .flex_shrink_0()
                .whitespace_nowrap()
                .px_2()
                .py_0p5()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .tooltip(simple_tooltip_builder(item.tooltip, colors))
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.spawn_new_session_on_host(host_id.clone(), window, cx);
                    }),
                )
                .child(item.label),
        );
    }

    let host_launch_bar = div()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .id("new-session-button")
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_md()
                .bg(rgb(colors.accent_primary))
                .border_1()
                .border_color(rgb(colors.accent_primary))
                .hover(|style| {
                    style
                        .bg(rgb(colors.accent_primary_hover))
                        .border_color(rgb(colors.accent_primary_hover))
                })
                .tooltip(simple_tooltip_builder(quick_new_tooltip, colors))
                .cursor_pointer()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(accent_foreground))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.spawn_new_session_on_active_or_default_host(window, cx);
                    }),
                )
                .child("+"),
        )
        .child(host_carousel_row);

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
                .gap_2()
                .px_3()
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(crate::APP_DISPLAY_NAME),
                )
                .child(render_sidebar_mode_toggle_button(
                    "sidebar-condense-button",
                    "‹",
                    "Condense Sidebar (⌘\\)",
                    colors,
                    cx,
                )),
        )
        .child(host_launch_bar)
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
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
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
                                    .text_color(rgb(theme::contrasting_foreground_for_bg(
                                        colors.status_attention,
                                    )))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|shell, _, window, cx| {
                                            shell.jump_next_attention_session(window, cx);
                                        }),
                                    )
                                    .child(format_unread_attention_label(unread_count)),
                            )
                        })
                        .child(
                            div()
                                .id("sidebar-session-tracker-button")
                                .px_1p5()
                                .py_0p5()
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
                                .tooltip(simple_tooltip_builder(
                                    "Session Tracker & History (⌘S)",
                                    colors,
                                ))
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_session_tracker(window, cx);
                                    }),
                                )
                                .child("History"),
                        ),
                ),
        )
        .child(session_list)
        .child(render_shortcut_strip(colors, cx))
        .child(footer_controls)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use code_buddy_core::{
        CockpitController, Host, HostId, SessionId, SessionStatus, ThemeColors, ThemePreset,
    };

    use super::{
        BUDDY_SPRITE_TOOLTIP, SESSION_DRAG_THRESHOLD_PX, SHORTCUT_STRIP_ITEMS,
        SIDEBAR_BUDDY_BUTTON_SIZE_PX, SessionDragReorderState, SessionItemPalette,
        ShortcutStripAction, SidebarItemSpan, build_host_carousel_items,
        build_sidebar_row_subtitle, compute_drop_slot_index, drop_slot_to_target_index,
        format_condensed_session_tooltip, format_quick_new_session_tooltip,
        format_unread_attention_label, is_local_host_target, normalize_sidebar_note,
        resolve_default_spawn_host, resolve_session_item_palette,
    };
    use crate::buddy_sprites::BUDDY_SPRITE_LOGICAL_PX;
    use crate::theme::{self, session_status_label};

    #[test]
    fn session_status_labels_omit_needs_input_and_map_remaining_statuses() {
        assert_eq!(
            session_status_label(SessionStatus::Running),
            Some("working")
        );
        assert_eq!(session_status_label(SessionStatus::NeedsAttention), None);
        assert_eq!(
            session_status_label(SessionStatus::Stopped),
            Some("stopped")
        );
        assert_eq!(session_status_label(SessionStatus::Error), Some("error"));
    }

    #[test]
    fn sidebar_row_subtitle_renders_plain_status_telemetry_and_note_without_lid_safe() {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);

        let local_plain =
            build_sidebar_row_subtitle(SessionStatus::Running, None, None, None, colors);
        assert_eq!(local_plain.segments.len(), 1);
        assert_eq!(local_plain.segments[0].text.as_ref(), "working");
        assert_eq!(local_plain.segments[0].color, colors.text_secondary);
        assert_eq!(local_plain.note, None);

        let attention_plain =
            build_sidebar_row_subtitle(SessionStatus::NeedsAttention, None, None, None, colors);
        assert!(attention_plain.segments.is_empty());
        assert_eq!(attention_plain.note, None);

        let remote_full = build_sidebar_row_subtitle(
            SessionStatus::NeedsAttention,
            Some(42),
            Some(2),
            Some("  running tests \n now  "),
            colors,
        );
        let texts: Vec<&str> = remote_full
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(texts, vec!["42%", "⚡2"]);
        assert!(
            texts
                .iter()
                .all(|seg| !seg.to_ascii_lowercase().contains("needs input"))
        );
        assert!(
            texts
                .iter()
                .all(|seg| !seg.to_ascii_lowercase().contains("lid-safe"))
        );
        assert_eq!(remote_full.segments[0].color, colors.context_warn);
        assert_eq!(remote_full.segments[1].color, colors.border_accent);
        assert_eq!(remote_full.note.as_deref(), Some("running tests now"));

        let low_context =
            build_sidebar_row_subtitle(SessionStatus::Stopped, Some(15), None, None, colors);
        let low_texts: Vec<&str> = low_context
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(low_texts, vec!["stopped", "15%"]);
        assert_eq!(low_context.segments[0].color, colors.text_muted);
        assert_eq!(low_context.segments[1].color, colors.status_running);

        let zero_subagents = build_sidebar_row_subtitle(
            SessionStatus::Error,
            Some(92),
            Some(0),
            Some("   "),
            colors,
        );
        let zero_texts: Vec<&str> = zero_subagents
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(zero_texts, vec!["error", "92%"]);
        assert_eq!(zero_subagents.segments[0].color, colors.status_error);
        assert_eq!(zero_subagents.segments[1].color, colors.status_error);
        assert_eq!(zero_subagents.note, None);
    }

    #[test]
    fn host_carousel_lists_all_registered_hosts_with_remote_first_and_resolves_default_spawn_host()
    -> Result<(), code_buddy_core::CoreError> {
        assert!(build_host_carousel_items(&[]).is_empty());

        let local_only = vec![Host::local(HostId::new("local"), "Local")];
        let local_items = build_host_carousel_items(&local_only);
        assert_eq!(local_items.len(), 1);
        assert_eq!(local_items[0].host_id, HostId::new("local"));
        assert_eq!(local_items[0].label, "+ local");
        assert_eq!(local_items[0].element_id, "new-host-session-local");
        assert_eq!(local_items[0].tooltip, "New local Session on Local");

        let multi_hosts = vec![
            Host::local(HostId::new("local"), "Local"),
            Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"),
            Host::remote_ssh(HostId::new("gpu"), "GPU Box", "gpu"),
        ];
        let multi_items = build_host_carousel_items(&multi_hosts);
        let labels: Vec<&str> = multi_items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, vec!["+ devbox", "+ gpu", "+ local"]);
        assert_eq!(multi_items[0].tooltip, "New SSH Session on Dev Box");
        assert_eq!(multi_items[1].tooltip, "New SSH Session on GPU Box");
        assert_eq!(multi_items[2].tooltip, "New local Session on Local");
        let unique_ids: HashSet<&str> = multi_items
            .iter()
            .map(|item| item.element_id.as_str())
            .collect();
        assert_eq!(unique_ids.len(), multi_items.len());

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
        let default_host = resolve_default_spawn_host(&controller);
        assert_eq!(default_host, Some(HostId::new("local")));
        assert!(is_local_host_target(&controller, default_host.as_ref()));
        assert_eq!(
            format_quick_new_session_tooltip(default_host.as_ref(), true),
            "New Session on local (⌘N)"
        );
        assert_eq!(
            format_quick_new_session_tooltip(None, false),
            "New Session (⌘N)"
        );

        let remote_session =
            controller.create_session(&HostId::new("devbox"), "remote".to_string(), None)?;
        controller.focus_session(remote_session)?;
        let remote_default = resolve_default_spawn_host(&controller);
        assert_eq!(remote_default, Some(HostId::new("devbox")));
        assert!(!is_local_host_target(&controller, remote_default.as_ref()));
        assert_eq!(
            format_quick_new_session_tooltip(remote_default.as_ref(), false),
            "New Session on devbox"
        );

        controller.close_session(remote_session)?;
        assert_eq!(
            resolve_default_spawn_host(&controller),
            Some(HostId::new("local"))
        );

        let local_session =
            controller.create_session(&HostId::new("local"), "local".to_string(), None)?;
        controller.focus_session(local_session)?;
        assert_eq!(
            resolve_default_spawn_host(&controller),
            Some(HostId::new("local"))
        );
        Ok(())
    }

    #[test]
    fn normalize_sidebar_note_collapses_whitespace_and_rejects_blank_notes() {
        assert_eq!(normalize_sidebar_note(""), None);
        assert_eq!(normalize_sidebar_note("   \t\n  "), None);
        assert_eq!(
            normalize_sidebar_note("  building\t\ncrate…  ").as_deref(),
            Some("building crate…")
        );
    }

    #[test]
    fn unread_attention_label_drops_cmd_shift_u_and_shows_waiting_copy() {
        assert_eq!(format_unread_attention_label(1), "1 waiting");
        assert_eq!(format_unread_attention_label(4), "4 waiting");
        assert!(!format_unread_attention_label(2).contains("⌘⇧U"));
    }

    #[test]
    fn shortcut_strip_items_highlight_arrows_and_wire_clickable_actions() {
        let keys: Vec<&str> = SHORTCUT_STRIP_ITEMS
            .iter()
            .map(|item| item.key_label)
            .collect();
        assert_eq!(keys, vec!["⌘↑↓", "⌘N", "⌘B", "⌘K"]);
        for key in &keys {
            assert!(!key.contains("1..9"));
            assert!(!key.contains("⇧U"));
        }

        assert!(SHORTCUT_STRIP_ITEMS[0].highlighted);
        assert_eq!(SHORTCUT_STRIP_ITEMS[0].action, None);
        assert_eq!(SHORTCUT_STRIP_ITEMS[0].tooltip, "Switch between Sessions");

        assert!(!SHORTCUT_STRIP_ITEMS[1].highlighted);
        assert_eq!(
            SHORTCUT_STRIP_ITEMS[1].action,
            Some(ShortcutStripAction::NewSession)
        );
        assert_eq!(SHORTCUT_STRIP_ITEMS[1].tooltip, "New Session");

        assert!(!SHORTCUT_STRIP_ITEMS[2].highlighted);
        assert_eq!(
            SHORTCUT_STRIP_ITEMS[2].action,
            Some(ShortcutStripAction::ToggleRightDrawer)
        );
        assert_eq!(
            SHORTCUT_STRIP_ITEMS[2].tooltip,
            "Toggle right panel (Tickets / Artifacts)"
        );

        assert!(!SHORTCUT_STRIP_ITEMS[3].highlighted);
        assert_eq!(
            SHORTCUT_STRIP_ITEMS[3].action,
            Some(ShortcutStripAction::ToggleCommandPalette)
        );
        assert_eq!(
            SHORTCUT_STRIP_ITEMS[3].tooltip,
            "Command Palette (Sessions, Files, Tickets, Actions)"
        );

        let unique_ids: HashSet<&str> = SHORTCUT_STRIP_ITEMS.iter().map(|item| item.id).collect();
        assert_eq!(unique_ids.len(), SHORTCUT_STRIP_ITEMS.len());
        assert!(unique_ids.iter().all(|id| !id.is_empty()));
    }

    #[test]
    fn buddy_sprite_hover_container_reserves_border_without_shrinking_retina_sprite() {
        assert_eq!(BUDDY_SPRITE_TOOLTIP, "Click to change icon");
        assert_eq!(
            SIDEBAR_BUDDY_BUTTON_SIZE_PX,
            BUDDY_SPRITE_LOGICAL_PX + 2.0 * theme::SIDEBAR_BUDDY_BORDER_PX
        );
        const {
            assert!(theme::SIDEBAR_META_FONT_PX >= 9.0 && theme::SIDEBAR_META_FONT_PX <= 10.0);
            assert!(theme::SIDEBAR_META_LINE_HEIGHT_PX == 12.0);
            assert!(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX == 44.0);
        }
    }

    #[test]
    fn condensed_session_tooltip_includes_title_status_host_and_dot_joined_telemetry_without_lid_safe()
     {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            format_condensed_session_tooltip(
                "Backend API",
                SessionStatus::Running,
                "local",
                None,
                None,
                colors,
            ),
            "Backend API\nworking · local"
        );
        let remote_attention = format_condensed_session_tooltip(
            "Remote Fuzzer",
            SessionStatus::NeedsAttention,
            "devbox",
            Some(42),
            Some(2),
            colors,
        );
        assert_eq!(remote_attention, "Remote Fuzzer\ndevbox · 42% · ⚡2");
        assert!(!remote_attention.contains("lid-safe"));
        assert_eq!(
            format_condensed_session_tooltip(
                "Waiting Local",
                SessionStatus::NeedsAttention,
                "local",
                None,
                None,
                colors,
            ),
            "Waiting Local\nlocal"
        );
        assert_eq!(
            format_condensed_session_tooltip(
                "Finished Build",
                SessionStatus::Stopped,
                "local",
                Some(15),
                Some(0),
                colors,
            ),
            "Finished Build\nstopped · local · 15%"
        );
        let broken_remote = format_condensed_session_tooltip(
            "Broken Runner",
            SessionStatus::Error,
            "devbox",
            Some(95),
            None,
            colors,
        );
        assert_eq!(broken_remote, "Broken Runner\nerror · devbox · 95%");
        assert!(!broken_remote.contains("lid-safe"));
    }

    #[test]
    fn session_item_palette_prioritizes_error_then_attention_then_active_picker_then_idle() {
        let colors = ThemeColors::resolve(ThemePreset::MonochromeDark, Some(0x22D3EE));
        assert_eq!(
            resolve_session_item_palette(true, true, SessionStatus::Error, false, colors),
            SessionItemPalette {
                border_color: Some(colors.status_error),
                bg_color: colors.bg_surface_active,
            }
        );
        assert_eq!(
            resolve_session_item_palette(true, false, SessionStatus::NeedsAttention, false, colors),
            SessionItemPalette {
                border_color: Some(colors.status_attention),
                bg_color: colors.bg_surface_active,
            }
        );
        assert_eq!(
            resolve_session_item_palette(
                false,
                false,
                SessionStatus::NeedsAttention,
                false,
                colors
            ),
            SessionItemPalette {
                border_color: Some(colors.status_attention),
                bg_color: colors.bg_panel,
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, true, SessionStatus::Running, true, colors),
            SessionItemPalette {
                border_color: Some(colors.status_attention),
                bg_color: colors.bg_panel,
            }
        );
        assert_eq!(
            resolve_session_item_palette(true, false, SessionStatus::Running, false, colors),
            SessionItemPalette {
                border_color: Some(colors.border_accent),
                bg_color: colors.bg_surface_active,
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Running, true, colors),
            SessionItemPalette {
                border_color: Some(colors.border_accent),
                bg_color: colors.bg_panel,
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Error, false, colors),
            SessionItemPalette {
                border_color: Some(colors.status_error),
                bg_color: colors.bg_panel,
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Running, false, colors),
            SessionItemPalette {
                border_color: None,
                bg_color: colors.bg_panel,
            }
        );
    }

    #[test]
    fn session_drag_reorder_requires_five_pixel_threshold_and_rejects_non_finite_coords()
    -> Result<(), String> {
        assert_eq!(SESSION_DRAG_THRESHOLD_PX, 5.0);
        assert_eq!(
            SessionDragReorderState::begin(SessionId::new(1), 0, f32::NAN),
            None
        );
        assert_eq!(
            SessionDragReorderState::begin(SessionId::new(1), 0, f32::INFINITY),
            None
        );

        let spans = vec![
            SidebarItemSpan {
                session_id: SessionId::new(1),
                top_y_px: 100.0,
                bottom_y_px: 144.0,
            },
            SidebarItemSpan {
                session_id: SessionId::new(2),
                top_y_px: 150.0,
                bottom_y_px: 194.0,
            },
            SidebarItemSpan {
                session_id: SessionId::new(3),
                top_y_px: 200.0,
                bottom_y_px: 244.0,
            },
        ];

        let mut drag =
            SessionDragReorderState::begin(SessionId::new(1), 0, 120.0).ok_or_else(|| {
                "expected finite press coordinate to initialize drag state".to_string()
            })?;
        assert!(!drag.is_dragging);
        assert_eq!(drag.target_index_for_drop(0, 3), None);

        assert!(!drag.update_pointer(124.9, &spans, 3));
        assert!(!drag.is_dragging);
        assert_eq!(drag.target_index_for_drop(0, 3), None);

        assert!(!drag.update_pointer(115.1, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(!drag.update_pointer(f32::NAN, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(drag.update_pointer(125.0, &spans, 3));
        assert!(drag.is_dragging);
        assert_eq!(drag.drop_slot_index, 1);

        assert!(!drag.update_pointer(124.0, &spans, 3));
        assert!(drag.is_dragging);
        assert_eq!(drag.drop_slot_index, 1);

        assert!(drag.update_pointer(121.0, &spans, 3));
        assert!(drag.is_dragging);
        assert_eq!(drag.drop_slot_index, 0);

        assert!(drag.update_pointer(230.0, &spans, 3));
        assert_eq!(drag.drop_slot_index, 3);
        assert_eq!(drag.target_index_for_drop(0, 3), Some(2));
        Ok(())
    }

    #[test]
    fn session_drag_drop_slot_and_target_index_handle_upward_downward_noop_and_variable_heights() {
        let expanded_spans = vec![
            SidebarItemSpan {
                session_id: SessionId::new(1),
                top_y_px: 80.0,
                bottom_y_px: 126.0,
            },
            SidebarItemSpan {
                session_id: SessionId::new(2),
                top_y_px: 130.0,
                bottom_y_px: 194.0,
            },
            SidebarItemSpan {
                session_id: SessionId::new(3),
                top_y_px: 198.0,
                bottom_y_px: 244.0,
            },
            SidebarItemSpan {
                session_id: SessionId::new(4),
                top_y_px: 248.0,
                bottom_y_px: 298.0,
            },
        ];

        assert_eq!(compute_drop_slot_index(10.0, &expanded_spans, 4, 1), 0);
        assert_eq!(compute_drop_slot_index(102.9, &expanded_spans, 4, 1), 0);
        assert_eq!(compute_drop_slot_index(103.0, &expanded_spans, 4, 1), 1);
        assert_eq!(compute_drop_slot_index(161.9, &expanded_spans, 4, 1), 1);
        assert_eq!(compute_drop_slot_index(162.0, &expanded_spans, 4, 1), 2);
        assert_eq!(compute_drop_slot_index(220.9, &expanded_spans, 4, 1), 2);
        assert_eq!(compute_drop_slot_index(221.0, &expanded_spans, 4, 1), 3);
        assert_eq!(compute_drop_slot_index(272.9, &expanded_spans, 4, 1), 3);
        assert_eq!(compute_drop_slot_index(273.0, &expanded_spans, 4, 1), 4);
        assert_eq!(compute_drop_slot_index(900.0, &expanded_spans, 4, 1), 4);

        assert_eq!(drop_slot_to_target_index(1, 0, 4), Some(0));
        assert_eq!(drop_slot_to_target_index(1, 1, 4), None);
        assert_eq!(drop_slot_to_target_index(1, 2, 4), None);
        assert_eq!(drop_slot_to_target_index(1, 3, 4), Some(2));
        assert_eq!(drop_slot_to_target_index(1, 4, 4), Some(3));
        assert_eq!(drop_slot_to_target_index(1, 99, 4), Some(3));

        assert_eq!(drop_slot_to_target_index(0, 0, 4), None);
        assert_eq!(drop_slot_to_target_index(0, 1, 4), None);
        assert_eq!(drop_slot_to_target_index(0, 2, 4), Some(1));
        assert_eq!(drop_slot_to_target_index(0, 3, 4), Some(2));
        assert_eq!(drop_slot_to_target_index(0, 4, 4), Some(3));

        assert_eq!(drop_slot_to_target_index(3, 0, 4), Some(0));
        assert_eq!(drop_slot_to_target_index(3, 1, 4), Some(1));
        assert_eq!(drop_slot_to_target_index(3, 2, 4), Some(2));
        assert_eq!(drop_slot_to_target_index(3, 3, 4), None);
        assert_eq!(drop_slot_to_target_index(3, 4, 4), None);

        assert_eq!(drop_slot_to_target_index(0, 0, 0), None);
        assert_eq!(drop_slot_to_target_index(0, 1, 1), None);
        assert_eq!(drop_slot_to_target_index(5, 0, 4), None);

        let degenerate = vec![SidebarItemSpan {
            session_id: SessionId::new(1),
            top_y_px: 0.0,
            bottom_y_px: 0.0,
        }];
        assert_eq!(compute_drop_slot_index(200.0, &degenerate, 2, 1), 1);
        assert_eq!(compute_drop_slot_index(200.0, &[], 2, 1), 1);
        assert_eq!(compute_drop_slot_index(f32::NAN, &expanded_spans, 4, 2), 0);
    }
}
