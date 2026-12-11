use std::cell::RefCell;
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Context, Div, FontWeight, MouseButton,
    PathBuilder, SharedString, Window, canvas, div, point, prelude::*, pulsating_between, px,
    relative, rgb, rgba,
};
use owo_mux_core::{
    CockpitController, ContextUsageLevel, DEFAULT_TERMINAL_FONT_FAMILY, EcosystemStatusBadge,
    HostId, HostKind, PanelSlot, Session, SessionId, SessionIndicator, SessionStatus,
    SidebarMenuItem, SidebarMenuTarget, ThemeColors, parse_hex_rgb_color,
};

use crate::buddy_sprites::BUDDY_SPRITE_LOGICAL_PX;
use crate::cockpit_shell::{CloseHoldTarget, CockpitShell};
use crate::panels::buddies_sliver::{
    ResolvedBuddyVisual, render_buddy_visual, resolve_buddy_visual,
};
use crate::panels::{
    BuddiesSliverState, STATUS_BAR_HEIGHT_PX, context_usage_color, render_close_icon,
    render_sessions_icon, simple_tooltip_builder, status_color,
};
use crate::sidebar_rename::{InlineSidebarRename, SidebarRenameTarget};
use crate::theme::{self, SIDEBAR_SESSION_ROW_HEIGHT_PX, session_status_label};

/// Logical width in pixels of the inline Session rename caret indicator.
const INLINE_RENAME_CARET_WIDTH_PX: f32 = 1.5;
/// Logical height in pixels of the inline Session rename caret indicator (matches `text_sm`).
const INLINE_RENAME_CARET_HEIGHT_PX: f32 = 14.0;
/// Mouse click count threshold that triggers inline Session rename on a Sidebar row.
const DOUBLE_CLICK_COUNT: usize = 2;
/// Maximum number of plain inline status/telemetry segments rendered on one Sidebar Session row (`status`, `%`).
const MAX_SIDEBAR_SUBTITLE_SEGMENTS: usize = 2;
/// Middle-dot separator placed between plain Sidebar Session subtitle segments.
const SIDEBAR_META_SEPARATOR: &str = "·";
/// Font size in logical pixels for Expanded Sidebar Session row titles (13 px balances legibility inside narrow indented folder rows).
const SIDEBAR_TITLE_FONT_PX: f32 = 13.0;
/// Line height in logical pixels for Expanded Sidebar Session row titles (17 px avoids GPUI's oversized 24 px `text_sm` default that pushed titles into the top border).
const SIDEBAR_TITLE_LINE_HEIGHT_PX: f32 = 17.0;
/// Outer logical size in pixels of the bare borderless inline Sidebar Buddy slot (`24×24 px`, `#678`).
const SIDEBAR_BUDDY_BUTTON_SIZE_PX: f32 = BUDDY_SPRITE_LOGICAL_PX;
/// Transparent RGBA hex value used for idle transparent borders on Sidebar rows and headers.
const TRANSPARENT_RGBA: u32 = 0x0000_0000;
/// Font size in logical pixels for the uppercase first-letter monogram shown when Buddies are OFF.
const SIDEBAR_MONOGRAM_FONT_PX: f32 = 12.0;
/// Minimum vertical pointer travel in logical pixels before a Sidebar Session or Folder press promotes into a reorder drag (`PROG-051`).
pub(crate) const SESSION_DRAG_THRESHOLD_PX: f32 = 5.0;
/// Hover duration (`400 ms`) over a collapsed Sidebar folder during drag before it auto-expands (`#678`).
pub(crate) const FOLDER_DRAG_AUTO_EXPAND_DURATION: Duration = Duration::from_millis(400);
/// Logical height in pixels of the `2 px` brass horizontal drop-insertion rail (`●───`, `#678`).
const DROP_INDICATOR_HEIGHT_PX: f32 = 2.0;
/// Vertical outset in logical pixels centering the `2 px` brass insertion rail inside inter-item gaps without shifting row layout.
const DROP_INDICATOR_OUTSET_PX: f32 = 3.0;
/// Diameter in logical pixels of the leading `●` brass end-cap dot on the insertion rail (`●───`).
const DROP_INDICATOR_CAP_SIZE_PX: f32 = 6.0;
/// Alpha channel byte (~45%) for the soft accent glow around the drop-insertion bar.
const DROP_INDICATOR_HALO_ALPHA: u8 = 0x73;
/// Blur radius in logical pixels of the soft accent glow around the drop-insertion bar.
const DROP_INDICATOR_HALO_BLUR_PX: f32 = 8.0;
/// Spread radius in logical pixels of the soft accent glow around the drop-insertion bar.
const DROP_INDICATOR_HALO_SPREAD_PX: f32 = 1.0;
/// Border width in logical pixels applied to active dashed-brass `GroupWithSession` and `IntoFolder` drop targets (`#678`).
const DROP_TARGET_BORDER_PX: f32 = 1.5;
/// Border width in logical pixels of the floating brass-bordered drag ghost card (`#678`).
const DRAG_GHOST_BORDER_PX: f32 = 1.5;
/// Vertical offset in logical pixels placing the drag ghost card strictly below the pointer (`#777`).
const DRAG_GHOST_CURSOR_Y_OFFSET_PX: f32 = 22.0;
/// Left inset in logical pixels shifting the drag ghost card right so drop targets stay readable (`#777`).
const DRAG_GHOST_LEFT_OFFSET_PX: f32 = 24.0;
/// Translucent opacity of the floating drag ghost card so target rows and badges remain visible (`#777`).
const DRAG_GHOST_OPACITY: f32 = 0.85;
/// Blend factor (22%) of `colors.accent_primary` over `colors.bg_surface_active` for active drop-target backgrounds.
const DROP_TARGET_BG_TINT_ALPHA: f32 = 0.22;
/// Dimmed opacity applied to the dragged Session row, Folder header, or Condensed tile while drag-reordering is active.
const DRAGGED_SESSION_OPACITY: f32 = 0.40;
/// Default display name pre-populated when creating a new Sidebar Session folder via drag-grouping or context menu (`PROG-051`).
pub(crate) const DEFAULT_NEW_FOLDER_NAME: &str = "New Folder";
/// Fraction of a root Session row's height at the top and bottom edges that resolves to insertion reordering; the center 50% groups into a new folder (`PROG-051`).
const DROP_EDGE_BAND_FRACTION: f32 = 0.25;
/// Diameter in logical pixels of the aggregate status indicator dot shown on collapsed Sidebar folders.
const FOLDER_STATUS_DOT_PX: f32 = 7.0;
/// Shared logical height in pixels for the `SESSIONS` header action buttons (`Manage` and `+`).
const SESSIONS_HEADER_BUTTON_HEIGHT_PX: f32 = 24.0;
/// Logical width and height in pixels of the crisp geometric icon centered inside Sidebar menu/app items.
const SIDEBAR_MENU_ICON_SIZE_PX: f32 = 14.0;
/// Diameter in logical pixels of the centered crimson radial hold-to-close button & ring (`#678`).
const CLOSE_HOLD_RING_SIZE_PX: f32 = 20.0;
/// Stroke width in logical pixels of the centered crimson radial progress ring around `×` (`#678`).
const CLOSE_HOLD_RING_STROKE_PX: f32 = 2.0;
/// Number of polyline segments approximating a full `360°` radial hold ring arc.
const CLOSE_HOLD_RING_SEGMENTS: usize = 32;
/// Font size in logical pixels for collapsible folder header chevrons (`▾` / `▸`).
const FOLDER_CHEVRON_FONT_PX: f32 = 10.0;
/// Font size in logical pixels for collapsible folder header labels (`11.5 px` semibold `--text-secondary`).
const FOLDER_HEADER_FONT_PX: f32 = 11.5;
/// Font size in logical pixels for right-aligned monospace folder counts (`10 px` `--text-muted`).
const FOLDER_COUNT_FONT_PX: f32 = 10.0;
/// Left margin in logical pixels aligning the `1 px` vertical tree rail directly under the folder chevron.
const TREE_RAIL_MARGIN_LEFT_PX: f32 = 11.0;
/// Left padding in logical pixels separating folder child rows from the `1 px` vertical tree rail.
const TREE_RAIL_PADDING_LEFT_PX: f32 = 9.0;
/// Vertical gap in logical pixels between folder child rows along the vertical tree rail.
const TREE_RAIL_ROW_GAP_PX: f32 = 3.0;
/// Vertical drag grip glyph revealed on Sidebar row hover (`#678`).
const DRAG_GRIP_GLYPH: &str = "⋮⋮";
/// Compact overlay badge copy shown on a root Session row while hovering its center drop zone to create a folder.
const GROUP_INTO_FOLDER_BADGE_LABEL: &str = "Group into folder";
/// Compact overlay badge copy shown on an Expanded Folder header while hovering it as an `IntoFolder` drop target.
const MOVE_INTO_FOLDER_BADGE_LABEL: &str = "Move into folder";
/// Soft purple glow alpha byte (~40%) applied around OwO Helper session rows and condensed tiles.
const HELPER_GLOW_ALPHA: u8 = 0x66;
/// Blur radius in logical pixels of the purple halo glow on OwO Helper session chrome.
const HELPER_GLOW_BLUR_PX: f32 = 8.0;
/// Subtle background tint factor blended with `colors.helper_accent` for idle OwO Helper rows.
const HELPER_BG_TINT_ALPHA: f32 = 0.14;
/// Stronger background tint factor blended with `colors.helper_accent` for the active OwO Helper row.
const HELPER_ACTIVE_BG_TINT_ALPHA: f32 = 0.24;
/// Compact pill label shown on the OwO Helper session row in the Expanded Sidebar.
const HELPER_BADGE_LABEL: &str = "HELPER";

/// Entity clicked to open the floating Left Sessions Sidebar context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarContextMenuTarget {
    /// Empty background space inside the Sessions panel.
    PanelBackground,
    /// Quick-Open launcher picker opened from the `+` button in the `Sessions` sub-bar (`#698`).
    QuickOpenLauncher,
    /// A specific Session row or Condensed tile.
    Session(SessionId),
    /// A specific Sidebar Session folder header or Condensed folder tile.
    Folder(String),
}

/// Kind of rendered visual item tracked by `SidebarItemSpan` during pointer drag hit-testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarSpanKind {
    /// A rendered Session row or Condensed Buddy tile mapped back to its `controller.sessions()` index and folder.
    SessionRow {
        /// Session displayed at this visual slot.
        session_id: SessionId,
        /// Zero-based index of `session_id` in `controller.sessions()`.
        session_index: usize,
        /// Owning folder identifier when rendered inside an expanded folder, or `None` for root rows.
        folder_id: Option<String>,
    },
    /// A rendered collapsible folder header or Condensed folder tile.
    FolderHeader {
        /// Stable identifier of the folder represented by this header.
        folder_id: String,
    },
}

/// Vertical window-coordinate span of one rendered Sidebar item (folder header or Session row/tile).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SidebarItemSpan {
    /// Semantic kind and identifier of the rendered item at this visual slot.
    pub kind: SidebarSpanKind,
    /// Top edge of the rendered item in logical window pixels.
    pub top_y_px: f32,
    /// Bottom edge of the rendered item in logical window pixels.
    pub bottom_y_px: f32,
}

/// Entity currently pressed or dragged inside the Left Sessions Sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarDragSource {
    /// Dragging a Session row or Condensed tile to reorder, group, or move into/out of a folder.
    Session(SessionId),
    /// Dragging a Sidebar folder header or Condensed folder tile to reorder top-level folders.
    Folder(String),
}

/// Resolved drag-and-drop intent computed purely from pointer Y against rendered `SidebarItemSpan`s (`RULE-024`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarDropTarget {
    /// Insert the dragged Session before `display_slot` (rendered as a `4 px` accent bar), updating folder membership to `target_folder_id`.
    InsertBefore {
        /// Zero-based visual display boundary (`0..=display_item_count`) where the horizontal accent bar renders.
        display_slot: usize,
        /// Zero-based insertion boundary (`0..=session_count`) in `controller.sessions()`.
        session_slot_index: usize,
        /// Destination folder identifier (`None` moves a foldered Session back to root).
        target_folder_id: Option<String>,
    },
    /// Group the dragged Session with another root Session (`[target, dragged]`) inside a newly created expanded folder.
    GroupWithSession(SessionId),
    /// Move the dragged Session directly into an existing folder and expand that folder.
    IntoFolder(String),
    /// Insert the dragged folder before `display_slot` (rendered as a `4 px` accent bar), targeting folder boundary `folder_slot_index` (`0..=folder_count`).
    InsertFolderBefore {
        /// Zero-based visual display boundary (`0..=display_item_count`) where the horizontal accent bar renders.
        display_slot: usize,
        /// Zero-based insertion boundary (`0..=folder_count`) in `controller.folders()`.
        folder_slot_index: usize,
    },
}

/// Pure drag-reorder and drag-to-folder state machine shared by Expanded rows/headers and Condensed tiles (`RULE-027`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionDragReorderState {
    /// Session or Folder currently being pressed or dragged.
    pub source: SidebarDragSource,
    /// Zero-based index of `source` in `controller.sessions()` or `controller.folders()` when the press began or refreshed.
    pub source_index: usize,
    /// Vertical window coordinate in logical pixels where the left mouse button was pressed.
    pub press_y_px: f32,
    /// Latest vertical window coordinate in logical pixels observed during pointer motion.
    pub current_y_px: f32,
    /// `true` once vertical travel reaches `SESSION_DRAG_THRESHOLD_PX` (`>= 5.0 px`).
    pub is_dragging: bool,
    /// Computed drop target (`InsertBefore`, `GroupWithSession`, `IntoFolder`, or `InsertFolderBefore`) while dragging.
    pub drop_target: Option<SidebarDropTarget>,
    /// Collapsed folder currently hovered as an `IntoFolder` drag target with its hover start timestamp and timer generation.
    pub hovered_collapsed_folder: Option<(String, Instant, u64)>,
    /// Monotonic generation counter invalidating stale `400 ms` collapsed-folder auto-expand timers.
    pub auto_expand_generation: u64,
}

impl SessionDragReorderState {
    /// Arms a potential Session drag interaction from a left mouse-down at `press_y_px`,
    /// returning `None` if `press_y_px` is non-finite.
    pub fn begin(session_id: SessionId, source_index: usize, press_y_px: f32) -> Option<Self> {
        if !press_y_px.is_finite() {
            return None;
        }
        Some(Self {
            source: SidebarDragSource::Session(session_id),
            source_index,
            press_y_px,
            current_y_px: press_y_px,
            is_dragging: false,
            drop_target: None,
            hovered_collapsed_folder: None,
            auto_expand_generation: 0,
        })
    }

    /// Arms a potential Folder reorder drag interaction from a left mouse-down at `press_y_px`,
    /// returning `None` if `folder_id` is blank or `press_y_px` is non-finite.
    pub fn begin_folder(
        folder_id: impl Into<String>,
        source_index: usize,
        press_y_px: f32,
    ) -> Option<Self> {
        let raw_id = folder_id.into();
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() || !press_y_px.is_finite() {
            return None;
        }
        Some(Self {
            source: SidebarDragSource::Folder(trimmed_id.to_string()),
            source_index,
            press_y_px,
            current_y_px: press_y_px,
            is_dragging: false,
            drop_target: None,
            hovered_collapsed_folder: None,
            auto_expand_generation: 0,
        })
    }

    /// Updates pointer position and activates dragging once travel reaches `SESSION_DRAG_THRESHOLD_PX`.
    ///
    /// `item_count` is `controller.sessions().len()` for Session drags or `controller.folders().len()` for Folder drags.
    /// Returns `true` only when visible drag state changed (activation or `drop_target` change)
    /// so callers avoid redundant GPUI repaints.
    pub fn update_pointer(
        &mut self,
        pointer_y_px: f32,
        spans: &[SidebarItemSpan],
        item_count: usize,
    ) -> bool {
        if !pointer_y_px.is_finite() {
            return false;
        }
        self.current_y_px = pointer_y_px;
        let was_dragging = self.is_dragging;
        let previous_target = self.drop_target.clone();
        if !self.is_dragging && (pointer_y_px - self.press_y_px).abs() >= SESSION_DRAG_THRESHOLD_PX
        {
            self.is_dragging = true;
        }
        if self.is_dragging {
            self.drop_target = match &self.source {
                SidebarDragSource::Session(session_id) => {
                    compute_sidebar_drop_target(*session_id, pointer_y_px, spans, item_count)
                }
                SidebarDragSource::Folder(folder_id) => compute_sidebar_folder_drop_target(
                    folder_id,
                    self.source_index,
                    pointer_y_px,
                    spans,
                    item_count,
                ),
            };
        }
        (!was_dragging && self.is_dragging)
            || (self.is_dragging && self.drop_target != previous_target)
    }

    /// Returns the active `SidebarDropTarget` when dragging is active, or `None` if threshold was never met.
    pub fn active_drop_target(&self) -> Option<&SidebarDropTarget> {
        self.is_dragging
            .then_some(self.drop_target.as_ref())
            .flatten()
    }

    /// Returns `true` when `session_id` is currently being actively dragged past the threshold.
    pub fn is_dragging_session(&self, session_id: SessionId) -> bool {
        self.is_dragging
            && matches!(self.source, SidebarDragSource::Session(dragged_id) if dragged_id == session_id)
    }

    /// Returns `true` when `folder_id` is currently being actively dragged past the threshold.
    pub fn is_dragging_folder(&self, folder_id: &str) -> bool {
        self.is_dragging
            && matches!(&self.source, SidebarDragSource::Folder(dragged_id) if dragged_id == folder_id)
    }

    /// Updates collapsed-folder hover tracking for the current `drop_target` and returns
    /// `Some((folder_id, generation))` only when a new `400 ms` auto-expand timer must be armed.
    pub fn sync_collapsed_folder_hover(
        &mut self,
        is_collapsed: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Option<(String, u64)> {
        let hovered_id = match self.active_drop_target() {
            Some(SidebarDropTarget::IntoFolder(folder_id)) if is_collapsed(folder_id) => {
                Some(folder_id.clone())
            }
            _ => None,
        };
        match hovered_id {
            Some(owned_id) => {
                if self
                    .hovered_collapsed_folder
                    .as_ref()
                    .is_some_and(|(current_id, _, _)| current_id == &owned_id)
                {
                    return None;
                }
                self.auto_expand_generation = self.auto_expand_generation.wrapping_add(1);
                let generation = self.auto_expand_generation;
                self.hovered_collapsed_folder = Some((owned_id.clone(), now, generation));
                Some((owned_id, generation))
            }
            None => {
                self.hovered_collapsed_folder = None;
                None
            }
        }
    }

    /// Consumes and returns the hovered collapsed folder identifier when `generation` matches
    /// and the drag has remained over that collapsed folder for at least `FOLDER_DRAG_AUTO_EXPAND_DURATION` (`400 ms`).
    pub fn take_ready_auto_expand_folder(
        &mut self,
        generation: u64,
        is_collapsed: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Option<String> {
        let (hovered_id, started_at, current_gen) = self.hovered_collapsed_folder.as_ref()?;
        if *current_gen != generation {
            return None;
        }
        let still_hovered = matches!(
            self.active_drop_target(),
            Some(SidebarDropTarget::IntoFolder(target_id)) if target_id == hovered_id
        );
        if !still_hovered || !is_collapsed(hovered_id) {
            self.hovered_collapsed_folder = None;
            return None;
        }
        if now.saturating_duration_since(*started_at) < FOLDER_DRAG_AUTO_EXPAND_DURATION {
            return None;
        }
        self.hovered_collapsed_folder.take().map(|(id, _, _)| id)
    }
}

/// Aggregated vertical span of one rendered folder header plus any immediately following expanded child rows.
struct FolderGroupSpan<'a> {
    /// Stable identifier of the folder represented by this group.
    folder_id: &'a str,
    /// Zero-based ordinal index of this folder in `controller.folders()`.
    folder_index: usize,
    /// Zero-based index of this folder's `FolderHeader` inside `display_items`.
    header_display_index: usize,
    /// Zero-based display boundary immediately following this folder and all its expanded children.
    after_display_index: usize,
    /// Top logical window pixel of the folder header.
    top_y_px: f32,
    /// Bottom logical window pixel of the folder header or its last expanded child Session row.
    bottom_y_px: f32,
}

/// Computes the pure folder insertion `SidebarDropTarget::InsertFolderBefore` from vertical pointer position
/// against rendered `SidebarItemSpan`s, returning `None` on invalid inputs, fewer than 2 folders, or adjacent no-op slots (`RULE-024`).
pub(crate) fn compute_sidebar_folder_drop_target(
    dragged_folder_id: &str,
    source_index: usize,
    pointer_y_px: f32,
    spans: &[SidebarItemSpan],
    folder_count: usize,
) -> Option<SidebarDropTarget> {
    if folder_count <= 1 || source_index >= folder_count || !pointer_y_px.is_finite() {
        return None;
    }

    let mut groups: Vec<FolderGroupSpan<'_>> = Vec::new();
    let mut next_folder_index = 0usize;
    for (display_index, span) in spans.iter().enumerate() {
        match &span.kind {
            SidebarSpanKind::FolderHeader { folder_id } => {
                let folder_index = next_folder_index;
                next_folder_index = next_folder_index.saturating_add(1);
                if span.top_y_px.is_finite()
                    && span.bottom_y_px.is_finite()
                    && span.bottom_y_px > span.top_y_px
                {
                    groups.push(FolderGroupSpan {
                        folder_id: folder_id.as_str(),
                        folder_index,
                        header_display_index: display_index,
                        after_display_index: display_index.saturating_add(1),
                        top_y_px: span.top_y_px,
                        bottom_y_px: span.bottom_y_px,
                    });
                }
            }
            SidebarSpanKind::SessionRow {
                folder_id: Some(row_folder_id),
                ..
            } => {
                if let Some(last_group) = groups.last_mut()
                    && last_group.folder_id == row_folder_id.as_str()
                {
                    last_group.after_display_index = display_index.saturating_add(1);
                    if span.top_y_px.is_finite()
                        && span.bottom_y_px.is_finite()
                        && span.bottom_y_px > span.top_y_px
                    {
                        last_group.bottom_y_px = last_group.bottom_y_px.max(span.bottom_y_px);
                    }
                }
            }
            SidebarSpanKind::SessionRow {
                folder_id: None, ..
            } => {}
        }
    }

    if groups.len() < 2 {
        return None;
    }
    let last_group = groups.last()?;
    let resolved_source_index = groups
        .iter()
        .find(|group| group.folder_id == dragged_folder_id)
        .map_or(source_index, |group| group.folder_index);

    let (display_slot, folder_slot_index) = groups
        .iter()
        .find_map(|group| {
            let midpoint_y = (group.top_y_px + group.bottom_y_px) * 0.5;
            (pointer_y_px < midpoint_y).then_some((group.header_display_index, group.folder_index))
        })
        .unwrap_or((
            last_group.after_display_index,
            last_group.folder_index.saturating_add(1).min(folder_count),
        ));

    drop_slot_to_target_index(resolved_source_index, folder_slot_index, folder_count)?;

    Some(SidebarDropTarget::InsertFolderBefore {
        display_slot,
        folder_slot_index,
    })
}

/// Extracts the visual display insertion boundary for Session or Folder horizontal drop bars (`RULE-027`).
const fn drop_insertion_display_slot(target: Option<&SidebarDropTarget>) -> Option<usize> {
    match target {
        Some(
            SidebarDropTarget::InsertBefore { display_slot, .. }
            | SidebarDropTarget::InsertFolderBefore { display_slot, .. },
        ) => Some(*display_slot),
        _ => None,
    }
}

/// Computes the pure `SidebarDropTarget` from vertical pointer position against rendered Sidebar spans.
pub(crate) fn compute_sidebar_drop_target(
    dragged_session_id: SessionId,
    pointer_y_px: f32,
    spans: &[SidebarItemSpan],
    session_count: usize,
) -> Option<SidebarDropTarget> {
    if session_count == 0 || !pointer_y_px.is_finite() {
        return None;
    }

    let valid_spans: Vec<(usize, &SidebarItemSpan)> = spans
        .iter()
        .enumerate()
        .filter(|(_, span)| {
            span.top_y_px.is_finite()
                && span.bottom_y_px.is_finite()
                && span.bottom_y_px > span.top_y_px
        })
        .collect();
    let &(first_index, first_span) = valid_spans.first()?;

    if pointer_y_px < first_span.top_y_px {
        return Some(match &first_span.kind {
            SidebarSpanKind::SessionRow {
                session_index,
                folder_id,
                ..
            } => SidebarDropTarget::InsertBefore {
                display_slot: first_index,
                session_slot_index: *session_index,
                target_folder_id: folder_id.clone(),
            },
            SidebarSpanKind::FolderHeader { .. } => valid_spans
                .iter()
                .find_map(|&(display_index, span)| match &span.kind {
                    SidebarSpanKind::SessionRow {
                        session_index,
                        folder_id: None,
                        ..
                    } => Some(SidebarDropTarget::InsertBefore {
                        display_slot: display_index,
                        session_slot_index: *session_index,
                        target_folder_id: None,
                    }),
                    _ => None,
                })
                .unwrap_or(SidebarDropTarget::InsertBefore {
                    display_slot: spans.len(),
                    session_slot_index: session_count,
                    target_folder_id: None,
                }),
        });
    }

    for window in valid_spans.iter().enumerate() {
        let (valid_pos, &(display_index, span)) = window;
        if pointer_y_px <= span.bottom_y_px {
            return Some(match &span.kind {
                SidebarSpanKind::FolderHeader { folder_id } => {
                    SidebarDropTarget::IntoFolder(folder_id.clone())
                }
                SidebarSpanKind::SessionRow {
                    session_id,
                    session_index,
                    folder_id,
                } => {
                    let height = span.bottom_y_px - span.top_y_px;
                    let midpoint_y = (span.top_y_px + span.bottom_y_px) * 0.5;
                    if *session_id != dragged_session_id && folder_id.is_none() {
                        let edge_px = height * DROP_EDGE_BAND_FRACTION;
                        if pointer_y_px < span.top_y_px + edge_px {
                            SidebarDropTarget::InsertBefore {
                                display_slot: display_index,
                                session_slot_index: *session_index,
                                target_folder_id: None,
                            }
                        } else if pointer_y_px <= span.bottom_y_px - edge_px {
                            SidebarDropTarget::GroupWithSession(*session_id)
                        } else {
                            SidebarDropTarget::InsertBefore {
                                display_slot: display_index.saturating_add(1),
                                session_slot_index: session_index.saturating_add(1),
                                target_folder_id: None,
                            }
                        }
                    } else if pointer_y_px < midpoint_y {
                        SidebarDropTarget::InsertBefore {
                            display_slot: display_index,
                            session_slot_index: *session_index,
                            target_folder_id: folder_id.clone(),
                        }
                    } else {
                        SidebarDropTarget::InsertBefore {
                            display_slot: display_index.saturating_add(1),
                            session_slot_index: session_index.saturating_add(1),
                            target_folder_id: folder_id.clone(),
                        }
                    }
                }
            });
        }

        if let Some(&(next_display_index, next_span)) = valid_spans.get(valid_pos + 1)
            && pointer_y_px < next_span.top_y_px
        {
            return Some(match (&span.kind, &next_span.kind) {
                (
                    _,
                    SidebarSpanKind::SessionRow {
                        session_index,
                        folder_id,
                        ..
                    },
                ) => SidebarDropTarget::InsertBefore {
                    display_slot: next_display_index,
                    session_slot_index: *session_index,
                    target_folder_id: folder_id.clone(),
                },
                (
                    SidebarSpanKind::SessionRow {
                        session_index,
                        folder_id,
                        ..
                    },
                    SidebarSpanKind::FolderHeader { .. },
                ) => SidebarDropTarget::InsertBefore {
                    display_slot: next_display_index,
                    session_slot_index: session_index.saturating_add(1),
                    target_folder_id: folder_id.clone(),
                },
                (
                    SidebarSpanKind::FolderHeader {
                        folder_id: prev_folder_id,
                    },
                    SidebarSpanKind::FolderHeader {
                        folder_id: next_folder_id,
                    },
                ) => {
                    let dist_prev = pointer_y_px - span.bottom_y_px;
                    let dist_next = next_span.top_y_px - pointer_y_px;
                    let chosen = if dist_prev <= dist_next {
                        prev_folder_id
                    } else {
                        next_folder_id
                    };
                    SidebarDropTarget::IntoFolder(chosen.clone())
                }
            });
        }
    }

    Some(SidebarDropTarget::InsertBefore {
        display_slot: spans.len(),
        session_slot_index: session_count,
        target_folder_id: None,
    })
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

/// Pure visual entry rendered inside the Left Sessions Sidebar list (shared by Expanded and Condensed modes, `RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarDisplayItem {
    /// Collapsible folder header displaying its name, child count, and aggregate child status.
    FolderHeader {
        /// Stable folder identifier.
        folder_id: String,
        /// User-visible folder display name.
        name: String,
        /// Whether child Sessions under this folder are collapsed.
        collapsed: bool,
        /// Total count of live Sessions currently assigned to this folder.
        child_count: usize,
        /// Highest-priority status among member Sessions (`NeedsAttention` > `Error` > `Running` > `Stopped`).
        aggregate_status: Option<SessionStatus>,
        /// `true` when at least one member Session has unread attention or `NeedsAttention` status.
        has_unread_attention: bool,
    },
    /// Visible Session row or Condensed tile rendered either inside an expanded folder or at root level.
    SessionRow {
        /// Session identifier rendered in this slot.
        session_id: SessionId,
        /// Zero-based index of `session_id` in `controller.sessions()`.
        session_index: usize,
        /// Owning folder identifier when rendered inside an expanded folder, or `None` at root.
        folder_id: Option<String>,
    },
}

/// Counts non-helper Sessions visible in the Left Sessions Sidebar (`RULE-024`).
pub(crate) fn count_sidebar_sessions(sessions: &[Session]) -> usize {
    sessions.iter().filter(|session| !session.is_helper).count()
}

/// Aggregates child count, highest-priority status (`NeedsAttention` > `Error` > `Running` > `Stopped`),
/// and unread-attention flag across all non-helper Sessions belonging to `folder_id` (`RULE-024`).
pub(crate) fn aggregate_folder_status(
    sessions: &[Session],
    folder_id: &str,
) -> (usize, Option<SessionStatus>, bool) {
    let mut count = 0usize;
    let mut has_attention = false;
    let mut has_error = false;
    let mut has_running = false;
    let mut has_stopped = false;
    let mut has_unread_attention = false;

    for session in sessions {
        if session.is_helper || session.folder_id.as_deref() != Some(folder_id) {
            continue;
        }
        count = count.saturating_add(1);
        if session.unread_attention || session.status == SessionStatus::NeedsAttention {
            has_attention = true;
            has_unread_attention = true;
        }
        match session.status {
            SessionStatus::NeedsAttention => has_attention = true,
            SessionStatus::Error => has_error = true,
            SessionStatus::Running => has_running = true,
            SessionStatus::Stopped => has_stopped = true,
        }
    }

    let aggregate = if has_attention {
        Some(SessionStatus::NeedsAttention)
    } else if has_error {
        Some(SessionStatus::Error)
    } else if has_running {
        Some(SessionStatus::Running)
    } else if has_stopped {
        Some(SessionStatus::Stopped)
    } else {
        None
    };

    (count, aggregate, has_unread_attention)
}

/// Projects folders (with expanded children) followed by unfoldered root non-helper Sessions in display order (`RULE-024`, `RULE-027`).
pub(crate) fn build_sidebar_display_items(
    controller: &CockpitController,
) -> Vec<SidebarDisplayItem> {
    let sessions = controller.sessions();
    let folders = controller.folders();
    let mut items = Vec::with_capacity(folders.len().saturating_add(sessions.len()));

    for folder in folders {
        let (child_count, aggregate_status, has_unread_attention) =
            aggregate_folder_status(sessions, &folder.id);
        items.push(SidebarDisplayItem::FolderHeader {
            folder_id: folder.id.clone(),
            name: folder.name.clone(),
            collapsed: folder.collapsed,
            child_count,
            aggregate_status,
            has_unread_attention,
        });
        if !folder.collapsed {
            for (session_index, session) in sessions.iter().enumerate() {
                if !session.is_helper && session.folder_id.as_deref() == Some(folder.id.as_str()) {
                    items.push(SidebarDisplayItem::SessionRow {
                        session_id: session.id,
                        session_index,
                        folder_id: Some(folder.id.clone()),
                    });
                }
            }
        }
    }

    for (session_index, session) in sessions.iter().enumerate() {
        if session.is_helper {
            continue;
        }
        let in_known_folder = session
            .folder_id
            .as_deref()
            .is_some_and(|folder_id| controller.folder(folder_id).is_some());
        if !in_known_folder {
            items.push(SidebarDisplayItem::SessionRow {
                session_id: session.id,
                session_index,
                folder_id: None,
            });
        }
    }

    items
}

/// Grouped render unit over `SidebarDisplayItem` preserving exact `display_index` values so consecutive expanded
/// children of the same folder share one continuous flex container (`RULE-024`, `RULE-027`).
#[derive(Debug, PartialEq, Eq)]
enum SidebarDisplayGroup<'a> {
    /// Standalone folder header or unfoldered root Session row at its exact `display_index`.
    Single {
        /// Zero-based index into `display_items` passed to `render_item_span_recorder` and drop-slot checks.
        display_index: usize,
        /// Borrowed display item at `display_index`.
        item: &'a SidebarDisplayItem,
    },
    /// Contiguous run of expanded child `SessionRow` entries belonging to `folder_id`.
    FolderChildren {
        /// Shared owning folder identifier for every entry in `children`.
        folder_id: &'a str,
        /// Ordered `(display_index, item)` pairs preserving exact `display_items` indices.
        children: Vec<(usize, &'a SidebarDisplayItem)>,
    },
}

/// Groups consecutive `SidebarDisplayItem::SessionRow` entries sharing `Some(folder_id)` into one
/// `SidebarDisplayGroup::FolderChildren` while leaving folder headers and root rows ungrouped (`RULE-024`, `RULE-027`).
fn group_sidebar_display_items(
    display_items: &[SidebarDisplayItem],
) -> Vec<SidebarDisplayGroup<'_>> {
    let mut groups: Vec<SidebarDisplayGroup<'_>> = Vec::with_capacity(display_items.len());
    for (display_index, item) in display_items.iter().enumerate() {
        if let SidebarDisplayItem::SessionRow {
            folder_id: Some(folder_id),
            ..
        } = item
        {
            if let Some(SidebarDisplayGroup::FolderChildren {
                folder_id: active_folder_id,
                children,
            }) = groups.last_mut()
                && *active_folder_id == folder_id.as_str()
            {
                children.push((display_index, item));
                continue;
            }
            groups.push(SidebarDisplayGroup::FolderChildren {
                folder_id: folder_id.as_str(),
                children: vec![(display_index, item)],
            });
        } else {
            groups.push(SidebarDisplayGroup::Single {
                display_index,
                item,
            });
        }
    }
    groups
}

/// Edge of a Sidebar item where the `4 px` horizontal drop-insertion bar attaches without shifting layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropBarEdge {
    /// Horizontal bar anchored just above the top edge of the item.
    Top,
    /// Horizontal bar anchored just below the bottom edge of the last item.
    Bottom,
}

/// Blends `colors.accent_primary` over `colors.bg_surface_active` so drop targets stand out from normal active rows.
fn drop_target_bg_color(colors: ThemeColors) -> u32 {
    theme::blend_rgb(
        colors.bg_surface_active,
        colors.accent_primary,
        DROP_TARGET_BG_TINT_ALPHA,
    )
}

/// Builds the soft accent halo shadow behind the drop-insertion bar and its end-cap dots.
fn drop_insertion_bar_halo(accent_primary: u32) -> Vec<BoxShadow> {
    let halo_rgba = (accent_primary << 8) | u32::from(DROP_INDICATOR_HALO_ALPHA);
    vec![BoxShadow {
        color: rgba(halo_rgba).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(DROP_INDICATOR_HALO_BLUR_PX),
        spread_radius: px(DROP_INDICATOR_HALO_SPREAD_PX),
    }]
}

/// Renders the leading `6×6 px` circular brass dot (`●`) of the `2 px` insertion rail (`●───`).
fn render_drop_insertion_cap(accent_primary: u32) -> AnyElement {
    div()
        .flex_shrink_0()
        .size(px(DROP_INDICATOR_CAP_SIZE_PX))
        .rounded_full()
        .bg(rgb(accent_primary))
        .shadow(drop_insertion_bar_halo(accent_primary))
        .into_any_element()
}

/// Renders a non-layout-shifting `2 px` brass insertion rail (`●───`) anchored to `edge` (`#678`).
fn render_drop_insertion_bar(edge: DropBarEdge, colors: ThemeColors) -> AnyElement {
    let base = div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(DROP_INDICATOR_CAP_SIZE_PX))
        .flex()
        .items_center()
        .child(render_drop_insertion_cap(colors.accent_primary))
        .child(
            div()
                .flex_1()
                .h(px(DROP_INDICATOR_HEIGHT_PX))
                .rounded_full()
                .bg(rgb(colors.accent_primary))
                .shadow(drop_insertion_bar_halo(colors.accent_primary)),
        );
    match edge {
        DropBarEdge::Top => base.top(px(-DROP_INDICATOR_OUTSET_PX)).into_any_element(),
        DropBarEdge::Bottom => base
            .bottom(px(-DROP_INDICATOR_OUTSET_PX))
            .into_any_element(),
    }
}

/// Renders a centered crimson radial progress ring around `×` during active `600 ms` Hold-to-Close (`#678`).
fn render_close_hold_radial_ring(fill_fraction: f32, stroke_color: u32) -> AnyElement {
    let clamped = fill_fraction.clamp(0.0, 1.0);
    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window, _cx| {
            let center_x = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let center_y = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            let radius =
                (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5 - 1.5)
                    .max(2.0);
            let mut track_builder = PathBuilder::stroke(px(CLOSE_HOLD_RING_STROKE_PX));
            for step in 0..=CLOSE_HOLD_RING_SEGMENTS {
                let angle = -TAU * 0.25 + TAU * (step as f32 / CLOSE_HOLD_RING_SEGMENTS as f32);
                let pt = point(
                    px(center_x + radius * angle.cos()),
                    px(center_y + radius * angle.sin()),
                );
                if step == 0 {
                    track_builder.move_to(pt);
                } else {
                    track_builder.line_to(pt);
                }
            }
            if let Ok(track_path) = track_builder.build() {
                window.paint_path(track_path, rgba((stroke_color << 8) | 0x38));
            }
            if clamped > 0.001 {
                let arc_steps = ((CLOSE_HOLD_RING_SEGMENTS as f32 * clamped).ceil() as usize).max(2);
                let mut arc_builder = PathBuilder::stroke(px(CLOSE_HOLD_RING_STROKE_PX));
                for step in 0..=arc_steps {
                    let frac = (step as f32 / arc_steps as f32) * clamped;
                    let angle = -TAU * 0.25 + TAU * frac;
                    let pt = point(
                        px(center_x + radius * angle.cos()),
                        px(center_y + radius * angle.sin()),
                    );
                    if step == 0 {
                        arc_builder.move_to(pt);
                    } else {
                        arc_builder.line_to(pt);
                    }
                }
                if let Ok(arc_path) = arc_builder.build() {
                    window.paint_path(arc_path, rgb(stroke_color));
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Returns the list-local top Y coordinate for the drag ghost card, offset strictly below the cursor and clamped non-negative (`#777`).
fn drag_ghost_top_y_px(current_y_px: f32, list_origin_y: f32) -> f32 {
    (current_y_px - list_origin_y + DRAG_GHOST_CURSOR_Y_OFFSET_PX).max(0.0)
}

/// Renders the lifted `1.5 px` brass-bordered ghost card tracking the pointer during Sidebar drag-to-reorder (`#678`).
fn render_drag_ghost_card(
    label: SharedString,
    buddy_visual: Option<ResolvedBuddyVisual>,
    top_y_px: f32,
    colors: ThemeColors,
) -> AnyElement {
    let leading: AnyElement = match buddy_visual {
        Some(visual) => render_buddy_visual(&visual, BUDDY_SPRITE_LOGICAL_PX, colors),
        None => div()
            .flex_shrink_0()
            .text_size(px(FOLDER_CHEVRON_FONT_PX))
            .text_color(rgb(colors.accent_primary))
            .child("▸")
            .into_any_element(),
    };
    div()
        .id("sidebar-drag-ghost-card")
        .absolute()
        .left(px(DRAG_GHOST_LEFT_OFFSET_PX))
        .right_2()
        .top(px(top_y_px.max(0.0)))
        .px_2()
        .py_1p5()
        .rounded(px(8.0))
        .border(px(DRAG_GHOST_BORDER_PX))
        .border_color(rgb(colors.accent_primary))
        .bg(rgb(colors.bg_surface_active))
        .shadow_md()
        .opacity(DRAG_GHOST_OPACITY)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(leading)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(SIDEBAR_TITLE_FONT_PX))
                        .line_height(px(SIDEBAR_TITLE_LINE_HEIGHT_PX))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(label),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.0))
                .text_color(rgb(colors.accent_primary))
                .child(DRAG_GRIP_GLYPH),
        )
        .into_any_element()
}

/// Renders a high-contrast accent pill badge in the top-right corner of an Expanded drop target.
fn render_drop_target_badge(
    label: &'static str,
    colors: ThemeColors,
    accent_foreground: u32,
) -> AnyElement {
    div()
        .absolute()
        .right_1p5()
        .top_0p5()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(rgb(colors.accent_primary))
        .text_size(px(theme::SIDEBAR_META_FONT_PX))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(accent_foreground))
        .child(label)
        .into_any_element()
}

/// Records the exact window-coordinate vertical span of rendered Sidebar item `display_index` during GPUI `prepaint`
/// without inserting a hitbox or blocking pointer/hover interactions.
fn render_item_span_recorder(
    display_index: usize,
    kind: SidebarSpanKind,
    item_spans: Rc<RefCell<Vec<SidebarItemSpan>>>,
) -> AnyElement {
    canvas(
        move |bounds, _window, _cx| {
            let mut spans = item_spans.borrow_mut();
            if let Some(slot) = spans.get_mut(display_index) {
                *slot = SidebarItemSpan {
                    kind: kind.clone(),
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

/// Renders the shared single-line inline rename editor used by both Sidebar Session rows and Folder headers (`RULE-027`).
fn render_inline_rename_input(
    element_id: String,
    rename_state: &InlineSidebarRename,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let input_content: AnyElement = if rename_state.is_all_selected() {
        div()
            .px_0p5()
            .rounded_sm()
            .bg(rgb(colors.accent_primary))
            .text_color(rgb(theme::contrasting_foreground_for_bg(
                colors.accent_primary,
            )))
            .overflow_hidden()
            .whitespace_nowrap()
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
        .id(SharedString::from(element_id))
        .w_full()
        .min_w_0()
        .px_1()
        .py_0p5()
        .rounded_sm()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .text_size(px(SIDEBAR_TITLE_FONT_PX))
        .line_height(px(SIDEBAR_TITLE_LINE_HEIGHT_PX))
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
}

/// Renders a compact aggregate status indicator dot for a collapsed folder (`NeedsAttention` pulses like a Session dot).
fn render_folder_status_dot(
    folder_id: &str,
    status: SessionStatus,
    colors: ThemeColors,
) -> AnyElement {
    let dot_color = status_color(status, colors);
    let base = div()
        .flex_shrink_0()
        .size(px(FOLDER_STATUS_DOT_PX))
        .rounded_full();
    if status == SessionStatus::Stopped {
        return base
            .border_1()
            .border_color(rgb(dot_color))
            .opacity(theme::STOPPED_RING_OPACITY)
            .into_any_element();
    }
    apply_attention_pulse(
        base.bg(rgb(dot_color)),
        format!("folder-attention-dot-pulse-{folder_id}"),
        status,
    )
}

/// Font size in logical pixels for the single-line Expanded Sidebar shortcut chips (10.5 px fits all 7 chips inside 243 px without wrapping).
const SHORTCUT_STRIP_FONT_PX: f32 = 10.5;
/// Line height in logical pixels for the single-line Expanded Sidebar shortcut chips (14 px gives crisp vertical centering).
const SHORTCUT_STRIP_LINE_HEIGHT_PX: f32 = 14.0;
/// Fixed logical height in pixels of each button inside the `26 px` Row 3 Col 1 5-column command bar.
const SHORTCUT_STRIP_CHIP_HEIGHT_PX: f32 = 24.0;

/// Action triggered when clicking a single-action button in the Row 3 Col 1 5-column command bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutStripAction {
    /// Spawns a new local Session (`Cmd+N`).
    NewSession,
    /// Toggles the Cmd+K fuzzy search & command palette (`Cmd+K`).
    ToggleCommandPalette,
    /// Toggles the built-in multi-Host System Monitor WebView Session (`⌘S`).
    ToggleSystemMonitor,
    /// Refreshes all Sessions, Tickets, and forces a terminal redraw (`Cmd+R`).
    ReloadAll,
}

/// Data-driven definition for one interactive hover-tooltip chip in the single-line Expanded Sidebar shortcut footer (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShortcutStripItem {
    /// Stable GPUI element identifier used for hover and tooltip state tracking.
    id: &'static str,
    /// Compact macOS shortcut glyph label displayed inside the chip.
    key_label: &'static str,
    /// Plain-English tooltip description shown on hover.
    tooltip: &'static str,
    /// Highlights the primary Session navigation hint (`⌘↑↓`) above secondary buttons.
    highlighted: bool,
    /// Click action for single-action shortcuts; `None` for directional pairs (`⌘↑↓`).
    action: Option<ShortcutStripAction>,
}

/// Single source of truth for the Row 3 Col 1 5-column command bar (`[⌘↑↓][⌘N][⌘K][⌘S][⌘R]`).
const SHORTCUT_STRIP_ITEMS: [ShortcutStripItem; 5] = [
    ShortcutStripItem {
        id: "sidebar-shortcut-switch-sessions",
        key_label: "⌘↑↓",
        tooltip: "Switch Sessions (⌘↑↓)",
        highlighted: true,
        action: None,
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-new-session",
        key_label: "⌘N",
        tooltip: "New Session (⌘N)",
        highlighted: false,
        action: Some(ShortcutStripAction::NewSession),
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-command-palette",
        key_label: "⌘K",
        tooltip: "Search & Commands (⌘K)",
        highlighted: false,
        action: Some(ShortcutStripAction::ToggleCommandPalette),
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-system-monitor",
        key_label: "⌘S",
        tooltip: "System Monitor (⌘S)",
        highlighted: false,
        action: Some(ShortcutStripAction::ToggleSystemMonitor),
    },
    ShortcutStripItem {
        id: "sidebar-shortcut-reload-all",
        key_label: "⌘R",
        tooltip: "Reload All (⌘R)",
        highlighted: false,
        action: Some(ShortcutStripAction::ReloadAll),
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

/// Maximum character count for a single-line truncated error summary shown in an expanded Sidebar row subtitle.
const SIDEBAR_ERROR_SUMMARY_MAX_CHARS: usize = 72;

/// Collapses whitespace in `message` and truncates to `SIDEBAR_ERROR_SUMMARY_MAX_CHARS` with `…` for Sidebar subtitles.
fn truncate_sidebar_error_summary(message: &str) -> Option<String> {
    let normalized = normalize_sidebar_note(message)?;
    let mut chars = normalized.chars();
    let head: String = chars.by_ref().take(SIDEBAR_ERROR_SUMMARY_MAX_CHARS).collect();
    if chars.next().is_some() {
        let trimmed = head.trim_end();
        Some(format!("{trimmed}…"))
    } else {
        Some(head)
    }
}

/// Formats the hover tooltip for an errored Expanded Sidebar Session row so the full error message is readable without clicking.
fn format_expanded_session_error_tooltip(
    status: SessionStatus,
    host_id: &str,
    error_message: Option<&str>,
) -> Option<String> {
    if status != SessionStatus::Error {
        return None;
    }
    let detail = error_message
        .map(str::trim)
        .filter(|msg| !msg.is_empty())
        .unwrap_or("Session exited with an error");
    Some(format!("Error ({host_id})\n{detail}"))
}

/// Pure view model for the plain unbordered status, telemetry, and optional Buddy note beneath a Sidebar Session title.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SidebarRowSubtitle {
    /// Ordered status and `·`-separated inline telemetry segments (`working`, `42%`).
    segments: Vec<SidebarMetaSegment>,
    /// Optional single-line pre-truncated Buddy status note or error summary rendered beneath `segments`.
    note: Option<String>,
    /// True when `note` displays a Session error summary so it renders in `colors.status_error`.
    note_is_error: bool,
}

/// Projects plain status text, context usage %, and a normalized Buddy note or truncated error summary for one Sidebar Session row.
fn build_sidebar_row_subtitle(
    status: SessionStatus,
    context_used_percent: Option<u8>,
    buddy_note: Option<&str>,
    error_message: Option<&str>,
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
    let error_summary = if status == SessionStatus::Error {
        error_message.and_then(truncate_sidebar_error_summary)
    } else {
        None
    };
    let (note, note_is_error) = match error_summary {
        Some(summary) => (Some(summary), true),
        None => (buddy_note.and_then(normalize_sidebar_note), false),
    };
    SidebarRowSubtitle {
        segments,
        note,
        note_is_error,
    }
}

/// Resting fraction of `status_attention` mixed with `border_subtle` at the trough of an organic attention breath (`PROG-051`).
const ATTENTION_BREATH_REST_MIX: f32 = 0.35;
/// Subtle warm surface tint fraction blended into a `NeedsAttention` Session card at peak breath (`PROG-051`).
const ATTENTION_BREATH_BG_TINT_MAX: f32 = 0.06;

/// Packs a 24-bit `0xRRGGBB` color into an opaque 32-bit `0xRRGGBBFF` RGBA value (`RULE-024`).
const fn opaque_rgba(rgb_hex: u32) -> u32 {
    (rgb_hex << 8) | 0xFF
}

/// Composites a 32-bit `0xRRGGBBAA` color over an opaque `0xRRGGBB` backdrop for dot cutouts and RGB blends (`RULE-024`).
fn composite_rgba_over_rgb(fg_rgba: u32, backdrop_rgb: u32) -> u32 {
    let alpha = (fg_rgba & 0xFF) as u8;
    let fg_rgb = fg_rgba >> 8;
    if alpha == 0xFF {
        fg_rgb
    } else {
        theme::blend_rgb(backdrop_rgb, fg_rgb, f32::from(alpha) / 255.0)
    }
}

/// Applies organic staggered-interval breathing outline and subtle surface tint to an unfocused Session needing attention (yellow), an unread-attention Session (yellow), or any Session in error (red) (`RULE-024`, `RULE-027`).
///
/// Active focused `NeedsAttention` Sessions with `unread_attention == false` keep their steady active accent palette instead of breathing yellow.
fn apply_attention_breathing_palette(
    palette: SessionItemPalette,
    session_seed: u64,
    is_active: bool,
    unread_attention: bool,
    status: SessionStatus,
    now_ms: u64,
    colors: ThemeColors,
) -> SessionItemPalette {
    let breathing_accent = if matches!(status, SessionStatus::Error) {
        Some(colors.status_error)
    } else if unread_attention || (!is_active && matches!(status, SessionStatus::NeedsAttention)) {
        Some(colors.status_attention)
    } else {
        None
    };
    let Some(accent_color) = breathing_accent else {
        return palette;
    };
    let breath = theme::organic_attention_breath_intensity(now_ms, session_seed);
    let dim_accent = theme::blend_rgb(
        colors.border_subtle,
        accent_color,
        ATTENTION_BREATH_REST_MIX,
    );
    let base_bg_rgb = composite_rgba_over_rgb(palette.bg_rgba, colors.bg_panel);
    SessionItemPalette {
        border_rgba: Some(opaque_rgba(theme::blend_rgb(
            dim_accent,
            accent_color,
            breath,
        ))),
        bg_rgba: opaque_rgba(theme::blend_rgb(
            base_bg_rgb,
            accent_color,
            ATTENTION_BREATH_BG_TINT_MAX * breath,
        )),
    }
}

/// Shared border highlight and background RGBA colors (`0xRRGGBBAA`) for Expanded Sidebar rows and Condensed rail tiles (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionItemPalette {
    /// Highlight border RGBA hex color, or `None` when idle so Condensed tiles keep a transparent 2 px border.
    border_rgba: Option<u32>,
    /// Background RGBA fill color for the Session row or Condensed tile.
    bg_rgba: u32,
}

/// Resolves border and background RGBA colors for a Session item across both Expanded and Condensed Sidebar modes (`RULE-027`).
///
/// Prioritizes `Error` (red) ahead of unfocused `NeedsAttention`/`unread_attention` (`status_attention`) and Satin Brass active/picker accent borders (`accent_card_border_rgba`),
/// while letting an active focused `NeedsAttention` Session (`!unread_attention`) render steady Satin Brass (`accent_card_border_rgba` + `accent_soft_rgba`).
const fn resolve_session_item_palette(
    is_active: bool,
    unread_attention: bool,
    status: SessionStatus,
    is_picker_target: bool,
    colors: ThemeColors,
) -> SessionItemPalette {
    let show_attention =
        unread_attention || (!is_active && matches!(status, SessionStatus::NeedsAttention));
    let border_rgba = if matches!(status, SessionStatus::Error) {
        Some(opaque_rgba(colors.status_error))
    } else if show_attention {
        Some(opaque_rgba(colors.status_attention))
    } else if is_active || is_picker_target {
        Some(theme::accent_card_border_rgba(colors))
    } else {
        None
    };
    let bg_rgba = if is_active {
        theme::accent_soft_rgba(colors)
    } else {
        opaque_rgba(colors.bg_panel)
    };
    SessionItemPalette {
        border_rgba,
        bg_rgba,
    }
}

/// Applies the distinct purple OwO Helper chrome (purple border + subtle purple tint) when `is_helper` is `true`,
/// while keeping `Error` and unfocused/unread `NeedsAttention` border cues highest priority (`RULE-027`).
fn apply_helper_session_palette(
    palette: SessionItemPalette,
    is_helper: bool,
    is_active: bool,
    unread_attention: bool,
    status: SessionStatus,
    colors: ThemeColors,
) -> SessionItemPalette {
    if !is_helper {
        return palette;
    }
    let has_urgent_border = matches!(status, SessionStatus::Error)
        || unread_attention
        || (!is_active && matches!(status, SessionStatus::NeedsAttention));
    let border_rgba = if has_urgent_border {
        palette.border_rgba
    } else {
        Some(opaque_rgba(colors.helper_accent))
    };
    let tint_alpha = if is_active {
        HELPER_ACTIVE_BG_TINT_ALPHA
    } else {
        HELPER_BG_TINT_ALPHA
    };
    let base_bg_rgb = composite_rgba_over_rgb(palette.bg_rgba, colors.bg_panel);
    let bg_rgba = opaque_rgba(theme::blend_rgb(
        base_bg_rgb,
        colors.helper_accent,
        tint_alpha,
    ));
    SessionItemPalette {
        border_rgba,
        bg_rgba,
    }
}

/// Builds the soft purple glow shadow around an OwO Helper session row or Condensed tile.
fn helper_session_glow_shadow(colors: ThemeColors) -> Vec<BoxShadow> {
    let glow_rgba = theme::rgba_with_alpha(colors.helper_accent, HELPER_GLOW_ALPHA);
    vec![BoxShadow {
        color: rgba(glow_rgba).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(HELPER_GLOW_BLUR_PX),
        spread_radius: px(0.5),
    }]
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

/// Extracts the uppercase first Unicode character of a trimmed Session title, falling back to `"?"` when empty.
pub(crate) fn session_monogram_initial(title: &str) -> String {
    title
        .trim()
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "?".to_string())
}

/// Selects whether a Sidebar Session avatar renders its canonical vector Buddy or its first-letter monogram tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarAvatarContent {
    /// Buddies ON: canonical vector Buddy sprite with bottom-right status dot.
    VectorBuddy,
    /// Buddies OFF: rounded first-letter monogram tile with bottom-right status dot.
    MonogramTile(String),
}

/// Pure helper deciding between canonical vector Buddy (ON) and first-letter monogram tile (OFF).
pub(crate) fn resolve_sidebar_avatar_content(
    buddies_visible: bool,
    session_title: &str,
) -> SidebarAvatarContent {
    if buddies_visible {
        SidebarAvatarContent::VectorBuddy
    } else {
        SidebarAvatarContent::MonogramTile(session_monogram_initial(session_title))
    }
}

/// Renders a clean `24×24 px` rounded monogram tile showing the Session's uppercase first letter
/// with the bottom-right status dot and optional pulsing red top-left recording dot when Buddies are OFF.
#[allow(clippy::too_many_arguments)]
fn render_session_monogram_tile(
    session_id: SessionId,
    initial: &str,
    status: SessionStatus,
    indicator: SessionIndicator,
    row_bg_hex: u32,
    now_ms: u64,
    colors: ThemeColors,
) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "sidebar-session-monogram-{}",
            session_id.raw()
        )))
        .relative()
        .flex_shrink_0()
        .size(px(SIDEBAR_BUDDY_BUTTON_SIZE_PX))
        .rounded_md()
        .bg(rgb(colors.bg_surface_active))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_size(px(SIDEBAR_MONOGRAM_FONT_PX))
                .line_height(px(SIDEBAR_MONOGRAM_FONT_PX))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(colors.text_primary))
                .child(initial.to_string()),
        )
        .when(indicator == SessionIndicator::Recording, |el| {
            el.child(render_recording_indicator_dot(
                row_bg_hex, 0.0, now_ms, colors,
            ))
        })
        .child(render_buddy_status_dot(
            session_id, status, row_bg_hex, colors,
        ))
        .into_any_element()
}

/// Renders the `9×9 px` semantic status dot with a `2 px` panel-colored cutout anchored at the Buddy's bottom-right corner (`#678`).
fn render_buddy_status_dot(
    session_id: SessionId,
    status: SessionStatus,
    row_bg_hex: u32,
    colors: ThemeColors,
) -> AnyElement {
    let dot_color = status_color(status, colors);
    let filled_dot = div()
        .absolute()
        .bottom(px(-1.0))
        .right(px(-1.0))
        .size(px(theme::SIDEBAR_BUDDY_STATUS_DOT_PX))
        .rounded_full()
        .bg(rgb(dot_color))
        .border_2()
        .border_color(rgb(row_bg_hex));

    apply_attention_pulse(
        filled_dot,
        format!("buddy-attention-dot-pulse-{}", session_id.raw()),
        status,
    )
}

/// Computes the pulsing opacity (`0.35..=1.0`) for a Session's recording corner dot at `now_ms` (`RULE-024`).
pub(super) fn recording_indicator_opacity(now_ms: u64) -> f32 {
    let breath = theme::smooth_breathing_intensity(now_ms, theme::CMD_B_BREATH_PERIOD_MS);
    0.35 + 0.65 * breath
}

/// Returns the theme accent color for an active `SessionShareMode` (`context_warn` amber for `Watch`, `status_error` red for `Drive`).
fn share_mode_badge_color(
    share_mode: &owo_mux_core::SessionShareMode,
    colors: ThemeColors,
) -> Option<u32> {
    match share_mode {
        owo_mux_core::SessionShareMode::None => None,
        owo_mux_core::SessionShareMode::Watch { .. } => Some(colors.context_warn),
        owo_mux_core::SessionShareMode::Drive { .. } => Some(colors.status_error),
    }
}

/// Renders the compact Sidebar `SHARED: WATCH · <peer>` (amber) / `SHARED: DRIVE · <peer>` (red) badge inline on the subtitle row.
fn render_sidebar_share_badge(
    share_mode: &owo_mux_core::SessionShareMode,
    colors: ThemeColors,
) -> Option<AnyElement> {
    let label = share_mode.badge_text()?;
    let accent = share_mode_badge_color(share_mode, colors)?;
    let fg = theme::contrasting_foreground_for_bg(accent);
    Some(
        div()
            .flex_shrink_0()
            .px(px(4.0))
            .py(px(1.0))
            .rounded(px(3.0))
            .bg(rgb(accent))
            .text_color(rgb(fg))
            .text_size(px(10.0))
            .line_height(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .overflow_hidden()
            .whitespace_nowrap()
            .child(label)
            .into_any_element(),
    )
}

/// Renders a pulsing red (`colors.status_error`) top-left corner `●` dot when `SessionIndicator::Recording` is active.
fn render_recording_indicator_dot(
    row_bg_hex: u32,
    inset_px: f32,
    now_ms: u64,
    colors: ThemeColors,
) -> AnyElement {
    div()
        .absolute()
        .top(px(inset_px))
        .left(px(inset_px))
        .size(px(theme::SIDEBAR_BUDDY_STATUS_DOT_PX))
        .rounded_full()
        .bg(rgb(colors.status_error))
        .border_1()
        .border_color(rgb(row_bg_hex))
        .opacity(recording_indicator_opacity(now_ms))
        .into_any_element()
}

/// Renders a bare borderless `24×24 px` Vector Buddy with a `9×9 px` bottom-right status dot
/// (`2 px` panel-colored cutout) and optional pulsing red top-left recording dot.
#[allow(clippy::too_many_arguments)]
fn render_inline_buddy_sprite(
    session_id: SessionId,
    status: SessionStatus,
    indicator: SessionIndicator,
    buddy_visual: Option<ResolvedBuddyVisual>,
    row_bg_hex: u32,
    now_ms: u64,
    colors: ThemeColors,
) -> AnyElement {
    let sprite_element = match buddy_visual {
        Some(visual) => render_buddy_visual(&visual, BUDDY_SPRITE_LOGICAL_PX, colors),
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
        .child(sprite_element)
        .when(indicator == SessionIndicator::Recording, |el| {
            el.child(render_recording_indicator_dot(
                row_bg_hex, 0.0, now_ms, colors,
            ))
        })
        .child(render_buddy_status_dot(
            session_id, status, row_bg_hex, colors,
        ))
        .into_any_element()
}

/// Renders a single-line status, `·`-separated telemetry, optional share badge, and optional Buddy/error note beneath a Sidebar Session title.
fn render_sidebar_row_subtitle(
    subtitle: SidebarRowSubtitle,
    share_badge: Option<AnyElement>,
    colors: ThemeColors,
) -> Option<AnyElement> {
    if subtitle.segments.is_empty() && subtitle.note.is_none() && share_badge.is_none() {
        return None;
    }
    let has_segments = !subtitle.segments.is_empty();
    let mut status_row = div()
        .flex()
        .flex_nowrap()
        .items_center()
        .gap_x_1()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(theme::SIDEBAR_META_FONT_PX))
        .line_height(px(theme::SIDEBAR_META_LINE_HEIGHT_PX));
    if let Some(badge) = share_badge {
        status_row = status_row.child(badge);
    }
    for (i, segment) in subtitle.segments.into_iter().enumerate() {
        if i > 0 {
            status_row = status_row.child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.text_muted))
                    .child(SIDEBAR_META_SEPARATOR),
            );
        }
        status_row = status_row.child(
            div()
                .flex_shrink_0()
                .text_color(rgb(segment.color))
                .child(segment.text),
        );
    }
    if let Some(note) = subtitle.note {
        let note_color = if subtitle.note_is_error {
            colors.status_error
        } else {
            colors.text_secondary
        };
        if has_segments {
            status_row = status_row.child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.text_muted))
                    .child(SIDEBAR_META_SEPARATOR),
            );
        }
        status_row = status_row.child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(rgb(note_color))
                .child(note),
        );
    }
    Some(status_row.into_any_element())
}

/// Renders the Row 3 Col 1 flush 5-column command bar (`[⌘↑↓][⌘N][⌘K][⌘B][⌘R]`) beneath the Sessions card (`RULE-027`).
fn render_shortcut_strip(
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let mut strip = div()
        .id("sidebar-command-bar")
        .flex_shrink_0()
        .w_full()
        .h(px(STATUS_BAR_HEIGHT_PX))
        .flex()
        .flex_row()
        .flex_nowrap()
        .items_center()
        .gap(px(5.0));

    for item in SHORTCUT_STRIP_ITEMS {
        let mut chip = div()
            .id(item.id)
            .flex_1()
            .min_w_0()
            .whitespace_nowrap()
            .h(px(SHORTCUT_STRIP_CHIP_HEIGHT_PX))
            .rounded(px(6.0))
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(SHORTCUT_STRIP_FONT_PX))
            .line_height(px(SHORTCUT_STRIP_LINE_HEIGHT_PX))
            .tooltip(simple_tooltip_builder(item.tooltip, colors));

        chip = if item.highlighted {
            chip.bg(rgba(theme::accent_soft_rgba(colors)))
                .border_color(rgba(theme::accent_card_border_rgba(colors)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.accent_primary))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        } else {
            chip.bg(rgb(colors.bg_panel))
                .border_color(rgb(colors.border_subtle))
                .text_color(rgb(colors.text_muted))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                        .text_color(rgb(colors.text_primary))
                })
        };

        if let Some(action) = item.action {
            chip = chip.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    match action {
                        ShortcutStripAction::NewSession => shell.spawn_new_session(window, cx),
                        ShortcutStripAction::ToggleCommandPalette => {
                            shell.toggle_command_palette(window, cx);
                        }
                        ShortcutStripAction::ToggleSystemMonitor => {
                            shell.toggle_system_monitor(window, cx);
                        }
                        ShortcutStripAction::ReloadAll => {
                            shell.refresh_all_and_redraw_terminal(cx);
                        }
                    }
                }),
            );
        }

        strip = strip.child(chip.child(item.key_label));
    }

    strip
}

/// Pure geometric icon variant rendered inside Sidebar menu and app cards (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarMenuIconKind {
    /// Folded-page document icon (`SidebarMenuTarget::ActiveArtifact`).
    DocumentPage,
    /// Minimal app launcher window frame (`SidebarMenuTarget::ConfiguredApp`).
    AppWindow,
}

/// Maps a `SidebarMenuTarget` to its crisp 14×14 px geometric icon variant (`RULE-024`, `RULE-027`).
const fn sidebar_menu_icon_kind(target: &SidebarMenuTarget) -> SidebarMenuIconKind {
    match target {
        SidebarMenuTarget::ActiveArtifact { .. } => SidebarMenuIconKind::DocumentPage,
        SidebarMenuTarget::ConfiguredApp { .. } => SidebarMenuIconKind::AppWindow,
    }
}

/// Returns the subtle muted kind subtitle rendered on line 2 of an Expanded Sidebar menu or app card (`RULE-024`, `RULE-027`).
fn sidebar_menu_item_subtitle(target: &SidebarMenuTarget) -> String {
    match target {
        SidebarMenuTarget::ActiveArtifact { .. } => {
            format!("menu {SIDEBAR_META_SEPARATOR} artifact")
        }
        SidebarMenuTarget::ConfiguredApp { .. } => {
            format!("app {SIDEBAR_META_SEPARATOR} launcher")
        }
    }
}

/// Renders one crisp 14×14 px pure-GPUI geometric icon for a Sidebar menu or app entry (`RULE-027`).
fn render_sidebar_menu_icon(target: &SidebarMenuTarget, color: u32) -> AnyElement {
    match sidebar_menu_icon_kind(target) {
        SidebarMenuIconKind::DocumentPage => {
            super::render_document_page_icon(color).into_any_element()
        }
        SidebarMenuIconKind::AppWindow => div()
            .flex_shrink_0()
            .size(px(SIDEBAR_MENU_ICON_SIZE_PX))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(12.0))
                    .h(px(10.0))
                    .rounded(px(2.0))
                    .border_1()
                    .border_color(rgb(color))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(div().w_full().h(px(3.0)).bg(rgb(color))),
            )
            .into_any_element(),
    }
}

/// Renders one Session-style menu or configured app card directly inside the scrollable Expanded `session_list`.
fn render_expanded_sidebar_menu_card(
    item: &SidebarMenuItem,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let target = item.target.clone();
    let close_target = item.target.clone();
    let is_closable = item.target.is_closable_tab();
    let close_button_id = format!("close-{}", item.id);
    let active = item.active;
    let icon_color = if active {
        theme::contrasting_accent_ui(colors, colors.bg_surface_active)
    } else {
        colors.text_secondary
    };
    let subtitle = sidebar_menu_item_subtitle(&item.target);
    let trailing_action: AnyElement = if is_closable {
        div()
            .id(SharedString::from(close_button_id))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .px_1()
            .py_0p5()
            .rounded_sm()
            .hover(|style| style.bg(rgb(colors.bg_surface)))
            .tooltip(simple_tooltip_builder("Close tab", colors))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.close_sidebar_menu_tab(close_target.clone(), window, cx);
                }),
            )
            .child(render_close_icon(colors.text_muted, 11.0))
            .into_any_element()
    } else {
        div()
            .flex_shrink_0()
            .px_1()
            .text_xs()
            .text_color(rgb(if active {
                colors.text_primary
            } else {
                colors.text_muted
            }))
            .child("›")
            .into_any_element()
    };

    div()
        .id(SharedString::from(item.id.clone()))
        .w_full()
        .h(px(SIDEBAR_SESSION_ROW_HEIGHT_PX))
        .flex_shrink_0()
        .overflow_hidden()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if active {
            rgb(colors.border_accent)
        } else {
            rgba(TRANSPARENT_RGBA)
        })
        .bg(if active {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_panel)
        })
        .hover(move |style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .border_color(rgb(if active {
                    colors.border_accent
                } else {
                    colors.border_subtle
                }))
        })
        .tooltip(simple_tooltip_builder(item.tooltip.clone(), colors))
        .flex()
        .items_center()
        .justify_between()
        .gap_1p5()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.activate_sidebar_menu_target(target.clone(), window, cx);
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .size(px(SIDEBAR_BUDDY_BUTTON_SIZE_PX))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(render_sidebar_menu_icon(&item.target, icon_color)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(SIDEBAR_TITLE_FONT_PX))
                                .line_height(px(SIDEBAR_TITLE_LINE_HEIGHT_PX))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if active {
                                    colors.text_primary
                                } else {
                                    colors.text_secondary
                                }))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(theme::SIDEBAR_META_FONT_PX))
                                .line_height(px(theme::SIDEBAR_META_LINE_HEIGHT_PX))
                                .text_color(rgb(colors.text_muted))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(subtitle),
                        ),
                ),
        )
        .child(trailing_action)
        .into_any_element()
}

/// Diameter in logical pixels of live ecosystem status dots in the sidebar strip.
const ECOSYSTEM_STATUS_DOT_PX: f32 = 6.0;

fn render_expanded_ecosystem_status_strip(
    badges: &[EcosystemStatusBadge],
    colors: ThemeColors,
) -> impl IntoElement + use<> {
    let mut strip = div()
        .id("sidebar-ecosystem-status-strip")
        .flex_shrink_0()
        .w_full()
        .px_2()
        .py_1p5()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1();

    for badge in badges {
        let dot_color = parse_hex_rgb_color(badge.dot_color_hex).unwrap_or(colors.text_muted);
        let id = SharedString::from(format!("sidebar-ecosystem-badge-{}", badge.service_id));
        strip = strip.child(
            div()
                .id(id)
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .tooltip(simple_tooltip_builder(badge.tooltip.clone(), colors))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(ECOSYSTEM_STATUS_DOT_PX))
                        .h(px(ECOSYSTEM_STATUS_DOT_PX))
                        .rounded_full()
                        .bg(rgb(dot_color)),
                )
                .child(
                    div()
                        .text_size(px(theme::SIDEBAR_META_FONT_PX))
                        .line_height(px(theme::SIDEBAR_META_LINE_HEIGHT_PX))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_secondary))
                        .child(badge.display_label.clone()),
                ),
        );
    }

    strip
}

/// Maps `CloseButtonHoldState::progress_at` (`0.5..=1.0`) to a full-tile `0.0..=1.0` sweep.
fn normalize_session_close_hold_fill(progress: f32) -> f32 {
    ((progress - 0.5) * 2.0).clamp(0.0, 1.0)
}

/// Renders the always-expanded Left Sidebar Panel (`268 px`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_sidebar_panel(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    menu_items: &[SidebarMenuItem],
    app_menu_items: &[SidebarMenuItem],
    ecosystem_badges: &[EcosystemStatusBadge],
    active_rename: Option<&InlineSidebarRename>,
    active_drag: Option<&SessionDragReorderState>,
    active_close_hold: Option<(CloseHoldTarget, f32)>,
    item_spans: &Rc<RefCell<Vec<SidebarItemSpan>>>,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let display_items = build_sidebar_display_items(controller);
    let previous_list_origin_y = item_spans
        .borrow()
        .first()
        .map(|span| span.top_y_px - 8.0)
        .filter(|y| y.is_finite() && *y > 0.0)
        .unwrap_or(104.0);
    {
        let mut spans = item_spans.borrow_mut();
        spans.clear();
        spans.resize(
            display_items.len(),
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(0),
                    session_index: 0,
                    folder_id: None,
                },
                top_y_px: 0.0,
                bottom_y_px: 0.0,
            },
        );
    }

    let active_id = controller.active_session_id();
    let sessions = controller.sessions();
    let active_visual_drag = active_drag.filter(|drag| drag.is_dragging);
    let active_drop_target = active_visual_drag.and_then(|drag| drag.drop_target.as_ref());
    let buddies_visible = controller.is_panel_visible(PanelSlot::BuddiesSliver);
    let projected_buddies = if buddies_visible {
        buddies_state.controller.project_buddies(controller, now_ms)
    } else {
        Vec::new()
    };
    let visible_session_count = count_sidebar_sessions(sessions);
    let default_spawn_host = resolve_default_spawn_host(controller);
    let quick_new_tooltip = format_quick_new_session_tooltip(
        default_spawn_host.as_ref(),
        is_local_host_target(controller, default_spawn_host.as_ref()),
    );
    let accent_foreground = theme::contrasting_foreground_for_bg(colors.accent_primary);

    let bypass_sidebar_scroll = visible_session_count == 0 && display_items.is_empty();
    let mut session_list = div()
        .id("sidebar-session-list")
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .when(!bypass_sidebar_scroll, |el| {
            el.gap_1().p_2().overflow_y_scroll()
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                shell.open_sidebar_context_menu(
                    SidebarContextMenuTarget::PanelBackground,
                    event.position,
                    window,
                    cx,
                );
            }),
        );

    let total_display_items = display_items.len();
    let insertion_display_slot = drop_insertion_display_slot(active_drop_target);
    let build_expanded_session_row = |display_index: usize,
                                      session_id: SessionId,
                                      session_index: usize,
                                      folder_id: &Option<String>,
                                      buddies_state: &mut BuddiesSliverState,
                                      cx: &mut Context<CockpitShell>|
     -> Option<AnyElement> {
        let session = sessions.get(session_index)?;
        let show_drop_before = insertion_display_slot == Some(display_index);
        let show_drop_after = insertion_display_slot.is_some_and(|display_slot| {
            display_index + 1 == total_display_items && display_slot >= total_display_items
        });
        let is_active = active_id == Some(session_id);
        let is_group_target = matches!(
            active_drop_target,
            Some(SidebarDropTarget::GroupWithSession(target_id)) if *target_id == session_id
        );

        let palette = apply_helper_session_palette(
            apply_attention_breathing_palette(
                resolve_session_item_palette(
                    is_active,
                    session.unread_attention,
                    session.status,
                    false,
                    colors,
                ),
                session_id.raw(),
                is_active,
                session.unread_attention,
                session.status,
                now_ms,
                colors,
            ),
            session.is_helper,
            is_active,
            session.unread_attention,
            session.status,
            colors,
        );
        let close_hold_progress = active_close_hold.as_ref().and_then(|(target, progress)| {
            (*target == CloseHoldTarget::Session(session_id)).then_some(*progress)
        });
        let close_hold_tile_fill = close_hold_progress.map(normalize_session_close_hold_fill);
        let row_border_rgba = if is_group_target {
            opaque_rgba(colors.accent_primary)
        } else if close_hold_progress.is_some() {
            opaque_rgba(colors.status_error)
        } else {
            palette
                .border_rgba
                .unwrap_or_else(|| opaque_rgba(colors.bg_panel))
        };
        let row_bg_rgba = if is_group_target {
            opaque_rgba(drop_target_bg_color(colors))
        } else {
            palette.bg_rgba
        };
        let row_bg_hex = composite_rgba_over_rgb(row_bg_rgba, colors.bg_panel);

        let title_color = if session.status == SessionStatus::Stopped {
            colors.text_muted
        } else {
            colors.text_primary
        };

        let matching_buddy = projected_buddies
            .get(session_index)
            .filter(|buddy| buddy.session_id == session_id);

        let leading_indicator =
            match resolve_sidebar_avatar_content(matching_buddy.is_some(), &session.title) {
                SidebarAvatarContent::VectorBuddy => {
                    let buddy_visual = matching_buddy
                        .and_then(|buddy| resolve_buddy_visual(buddy, &mut buddies_state.sprites));
                    render_inline_buddy_sprite(
                        session_id,
                        session.status,
                        session.indicator,
                        buddy_visual,
                        row_bg_hex,
                        now_ms,
                        colors,
                    )
                }
                SidebarAvatarContent::MonogramTile(initial) => render_session_monogram_tile(
                    session_id,
                    &initial,
                    session.status,
                    session.indicator,
                    row_bg_hex,
                    now_ms,
                    colors,
                ),
            };

        let external_subtitle = session
            .external_app
            .as_ref()
            .and_then(|target| target.subtitle.as_deref());
        let buddy_note = matching_buddy.and_then(|buddy| buddy.note.as_deref());
        let subtitle = build_sidebar_row_subtitle(
            session.status,
            session.telemetry.context_used_percent,
            external_subtitle.or(buddy_note),
            session.error_message.as_deref(),
            colors,
        );
        let expanded_error_tooltip = format_expanded_session_error_tooltip(
            session.status,
            session.host_id.as_str(),
            session.error_message.as_deref(),
        );
        let row_rename = active_rename.filter(|state| state.session_id() == Some(session_id));

        let title_element: AnyElement = if let Some(rename_state) = row_rename {
            render_inline_rename_input(
                format!("sidebar-rename-input-{}", session_id.raw()),
                rename_state,
                colors,
                cx,
            )
        } else {
            div()
                .w_full()
                .min_w_0()
                .text_size(px(SIDEBAR_TITLE_FONT_PX))
                .line_height(px(SIDEBAR_TITLE_LINE_HEIGHT_PX))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgb(title_color))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(session.title.clone())
                .into_any_element()
        };

        let subtitle_element = render_sidebar_row_subtitle(
            subtitle,
            render_sidebar_share_badge(&session.share_mode, colors),
            colors,
        );
        let title_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .child(title_element)
            .when_some(subtitle_element, |el, sub| el.child(sub));

        let is_dragged_item =
            active_visual_drag.is_some_and(|drag| drag.is_dragging_session(session_id));
        let close_glyph_color = match close_hold_tile_fill {
            Some(fill) if fill >= 0.85 => theme::contrasting_foreground_for_bg(colors.status_error),
            Some(_) => colors.text_primary,
            None => colors.text_muted,
        };

        let row_group = SharedString::from(format!("sidebar-row-group-{}", session_id.raw()));
        let row = div()
            .id(SharedString::from(format!(
                "sidebar-session-{}",
                session_id.raw()
            )))
            .group(row_group.clone())
            .relative()
            .w_full()
            .h(px(SIDEBAR_SESSION_ROW_HEIGHT_PX))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded(px(8.0))
            .cursor_pointer()
            .when(is_group_target, |el| {
                el.border(px(DROP_TARGET_BORDER_PX)).border_dashed()
            })
            .when(!is_group_target, |el| el.border_1())
            .border_color(rgba(row_border_rgba))
            .bg(rgba(row_bg_rgba))
            .when(session.is_helper && !is_group_target, |el| {
                el.shadow(helper_session_glow_shadow(colors))
            })
            .when(is_dragged_item, |el| el.opacity(DRAGGED_SESSION_OPACITY))
            .when(!is_group_target, |el| {
                el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            })
            .when_some(expanded_error_tooltip, |el, tip| {
                el.tooltip(simple_tooltip_builder(tip, colors))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= DOUBLE_CLICK_COUNT {
                        shell.start_session_rename(session_id, window, cx);
                    } else {
                        shell.handle_sidebar_session_mouse_down(
                            session_id,
                            session_index,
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
                    shell.open_sidebar_context_menu(
                        SidebarContextMenuTarget::Session(session_id),
                        event.position,
                        window,
                        cx,
                    );
                }),
            )
            .child(render_item_span_recorder(
                display_index,
                SidebarSpanKind::SessionRow {
                    session_id,
                    session_index,
                    folder_id: folder_id.clone(),
                },
                Rc::clone(item_spans),
            ))
            .when_some(close_hold_tile_fill, |el, tile_fill| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .overflow_hidden()
                        .rounded(px(8.0))
                        .child(
                            div()
                                .h_full()
                                .w(relative(tile_fill))
                                .bg(rgba((colors.status_error << 8) | 0x42)),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(leading_indicator)
                    .child(title_column),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_shrink_0()
                    .when(session.is_helper, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!(
                                    "sidebar-helper-badge-{}",
                                    session_id.raw()
                                )))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_1()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.helper_accent))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::contrasting_foreground_for_bg(
                                    colors.helper_accent,
                                )))
                                .child(HELPER_BADGE_LABEL),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "drag-grip-session-{}",
                                session_id.raw()
                            )))
                            .flex_shrink_0()
                            .text_size(px(10.0))
                            .text_color(rgb(colors.text_muted))
                            .when(!is_dragged_item, |el| {
                                el.opacity(0.0)
                                    .group_hover(row_group.clone(), |style| style.opacity(0.75))
                            })
                            .child(DRAG_GRIP_GLYPH),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "close-session-{}",
                                session_id.raw()
                            )))
                            .relative()
                            .size(px(CLOSE_HOLD_RING_SIZE_PX))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .text_xs()
                            .text_color(rgb(close_glyph_color))
                            .when(close_hold_progress.is_none(), |el| {
                                el.opacity(0.0)
                                    .group_hover(row_group.clone(), |style| style.opacity(1.0))
                                    .hover(|style| {
                                        style
                                            .bg(rgb(colors.bg_surface))
                                            .text_color(rgb(colors.text_primary))
                                    })
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.begin_close_button_press(
                                        CloseHoldTarget::Session(session_id),
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    if shell.finish_close_button_release(
                                        &CloseHoldTarget::Session(session_id),
                                        window,
                                        cx,
                                    ) {
                                        cx.stop_propagation();
                                    }
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(move |shell, _, _window, cx| {
                                    shell.cancel_close_button_hold(
                                        Some(&CloseHoldTarget::Session(session_id)),
                                        cx,
                                    );
                                }),
                            )
                            .on_hover(cx.listener(move |shell, hovered: &bool, _window, cx| {
                                if !hovered {
                                    shell.cancel_close_button_hold(
                                        Some(&CloseHoldTarget::Session(session_id)),
                                        cx,
                                    );
                                }
                            }))
                            .when_some(close_hold_tile_fill, |el, tile_fill| {
                                el.child(render_close_hold_radial_ring(
                                    tile_fill,
                                    colors.status_error,
                                ))
                            })
                            .child(
                                div()
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(render_close_icon(close_glyph_color, 11.0)),
                            ),
                    ),
            )
            .when(is_group_target, |el| {
                el.child(render_drop_target_badge(
                    GROUP_INTO_FOLDER_BADGE_LABEL,
                    colors,
                    accent_foreground,
                ))
            });

        if show_drop_before || show_drop_after {
            let wrapped = div()
                .relative()
                .w_full()
                .flex_shrink_0()
                .child(row)
                .when(show_drop_before, |el| {
                    el.child(render_drop_insertion_bar(DropBarEdge::Top, colors))
                })
                .when(show_drop_after, |el| {
                    el.child(render_drop_insertion_bar(DropBarEdge::Bottom, colors))
                });
            Some(wrapped.into_any_element())
        } else {
            Some(row.into_any_element())
        }
    };

    for group in group_sidebar_display_items(&display_items) {
        match group {
            SidebarDisplayGroup::Single {
                display_index,
                item:
                    SidebarDisplayItem::FolderHeader {
                        folder_id,
                        name,
                        collapsed,
                        child_count,
                        aggregate_status,
                        has_unread_attention,
                    },
            } => {
                let show_drop_before = insertion_display_slot == Some(display_index);
                let show_drop_after = insertion_display_slot.is_some_and(|display_slot| {
                    display_index + 1 == total_display_items && display_slot >= total_display_items
                });
                let is_drop_into_folder = matches!(
                    active_drop_target,
                    Some(SidebarDropTarget::IntoFolder(target_id)) if target_id == folder_id
                );
                let is_dragged_folder =
                    active_visual_drag.is_some_and(|drag| drag.is_dragging_folder(folder_id));
                let folder_rename = active_rename.filter(|state| {
                    matches!(
                        state.target(),
                        SidebarRenameTarget::Folder(target_id) if target_id == folder_id
                    )
                });
                let is_renaming_folder = folder_rename.is_some();
                let chevron = if *collapsed { "▸" } else { "▾" };
                let header_border_color = if is_drop_into_folder {
                    Some(colors.accent_primary)
                } else if *collapsed && *has_unread_attention {
                    Some(colors.status_attention)
                } else {
                    None
                };
                let header_bg_color = if is_drop_into_folder {
                    drop_target_bg_color(colors)
                } else {
                    colors.bg_panel
                };
                let click_folder_id = folder_id.clone();
                let menu_folder_id = folder_id.clone();
                let close_down_folder_id = folder_id.clone();
                let close_up_folder_id = folder_id.clone();
                let close_out_folder_id = folder_id.clone();
                let close_hover_folder_id = folder_id.clone();
                let folder_close_hold_progress =
                    active_close_hold.as_ref().and_then(|(target, progress)| {
                        matches!(target, CloseHoldTarget::Folder(held_id) if held_id == folder_id)
                            .then_some(*progress)
                    });
                let folder_close_hold_fill =
                    folder_close_hold_progress.map(normalize_session_close_hold_fill);
                let folder_close_glyph_color = match folder_close_hold_fill {
                    Some(fill) if fill >= 0.85 => {
                        theme::contrasting_foreground_for_bg(colors.status_error)
                    }
                    Some(_) => colors.text_primary,
                    None => colors.text_muted,
                };

                let name_element: AnyElement = if let Some(rename_state) = folder_rename {
                    render_inline_rename_input(
                        format!("sidebar-folder-rename-input-{folder_id}"),
                        rename_state,
                        colors,
                        cx,
                    )
                } else {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(FOLDER_HEADER_FONT_PX))
                        .line_height(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_secondary))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(name.clone())
                        .into_any_element()
                };

                let folder_group = SharedString::from(format!("sidebar-folder-group-{folder_id}"));
                let folder_header = div()
                    .id(SharedString::from(format!("sidebar-folder-{folder_id}")))
                    .group(folder_group.clone())
                    .relative()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(7.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(is_drop_into_folder, |el| {
                        el.border(px(DROP_TARGET_BORDER_PX)).border_dashed()
                    })
                    .when(!is_drop_into_folder, |el| el.border_1())
                    .border_color(match header_border_color {
                        Some(hex) => rgb(hex),
                        None => rgba(TRANSPARENT_RGBA),
                    })
                    .bg(rgb(header_bg_color))
                    .when(is_dragged_folder, |el| el.opacity(DRAGGED_SESSION_OPACITY))
                    .when(!is_drop_into_folder, |el| {
                        el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if is_renaming_folder {
                                return;
                            }
                            if event.click_count >= DOUBLE_CLICK_COUNT {
                                shell.start_folder_rename(&click_folder_id, window, cx);
                            } else {
                                shell.handle_sidebar_folder_mouse_down(
                                    &click_folder_id,
                                    f32::from(event.position.y),
                                    cx,
                                );
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            shell.open_sidebar_context_menu(
                                SidebarContextMenuTarget::Folder(menu_folder_id.clone()),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(render_item_span_recorder(
                        display_index,
                        SidebarSpanKind::FolderHeader {
                            folder_id: folder_id.clone(),
                        },
                        Rc::clone(item_spans),
                    ))
                    .when_some(folder_close_hold_fill, |el, fill| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .overflow_hidden()
                                .rounded(px(6.0))
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(fill))
                                        .bg(rgba((colors.status_error << 8) | 0x42)),
                                ),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(FOLDER_CHEVRON_FONT_PX))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(chevron),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(name_element),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(*collapsed, |el| {
                                el.when_some(*aggregate_status, |el, status| {
                                    el.child(render_folder_status_dot(folder_id, status, colors))
                                })
                            })
                            .child(
                                div()
                                    .font_family(DEFAULT_TERMINAL_FONT_FAMILY)
                                    .text_size(px(FOLDER_COUNT_FONT_PX))
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("{child_count}")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("close-folder-{folder_id}")))
                                    .relative()
                                    .size(px(CLOSE_HOLD_RING_SIZE_PX))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .text_xs()
                                    .text_color(rgb(folder_close_glyph_color))
                                    .when(folder_close_hold_progress.is_none(), |el| {
                                        el.opacity(0.0)
                                            .group_hover(folder_group.clone(), |style| {
                                                style.opacity(1.0)
                                            })
                                            .hover(|style| {
                                                style
                                                    .bg(rgb(colors.bg_surface))
                                                    .text_color(rgb(colors.text_primary))
                                            })
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            shell.begin_close_button_press(
                                                CloseHoldTarget::Folder(
                                                    close_down_folder_id.clone(),
                                                ),
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, window, cx| {
                                            if shell.finish_close_button_release(
                                                &CloseHoldTarget::Folder(
                                                    close_up_folder_id.clone(),
                                                ),
                                                window,
                                                cx,
                                            ) {
                                                cx.stop_propagation();
                                            }
                                        }),
                                    )
                                    .on_mouse_up_out(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, _window, cx| {
                                            shell.cancel_close_button_hold(
                                                Some(&CloseHoldTarget::Folder(
                                                    close_out_folder_id.clone(),
                                                )),
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_hover(cx.listener(
                                        move |shell, hovered: &bool, _window, cx| {
                                            if !hovered {
                                                shell.cancel_close_button_hold(
                                                    Some(&CloseHoldTarget::Folder(
                                                        close_hover_folder_id.clone(),
                                                    )),
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                                    .when_some(folder_close_hold_fill, |el, fill| {
                                        el.child(render_close_hold_radial_ring(
                                            fill,
                                            colors.status_error,
                                        ))
                                    })
                                    .child(
                                        div()
                                            .relative()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(render_close_icon(
                                                folder_close_glyph_color,
                                                11.0,
                                            )),
                                    ),
                            ),
                    )
                    .when(is_drop_into_folder, |el| {
                        el.child(render_drop_target_badge(
                            MOVE_INTO_FOLDER_BADGE_LABEL,
                            colors,
                            accent_foreground,
                        ))
                    })
                    .when(show_drop_before, |el| {
                        el.child(render_drop_insertion_bar(DropBarEdge::Top, colors))
                    })
                    .when(show_drop_after, |el| {
                        el.child(render_drop_insertion_bar(DropBarEdge::Bottom, colors))
                    });

                session_list = session_list.child(folder_header);
            }
            SidebarDisplayGroup::Single {
                display_index,
                item:
                    SidebarDisplayItem::SessionRow {
                        session_id,
                        session_index,
                        folder_id,
                    },
            } => {
                if let Some(row) = build_expanded_session_row(
                    display_index,
                    *session_id,
                    *session_index,
                    folder_id,
                    buddies_state,
                    cx,
                ) {
                    session_list = session_list.child(row);
                }
            }
            SidebarDisplayGroup::FolderChildren { children, .. } => {
                let mut folder_child_rows = Vec::with_capacity(children.len());
                for (display_index, child_item) in children {
                    if let SidebarDisplayItem::SessionRow {
                        session_id,
                        session_index,
                        folder_id,
                    } = child_item
                        && let Some(row) = build_expanded_session_row(
                            display_index,
                            *session_id,
                            *session_index,
                            folder_id,
                            buddies_state,
                            cx,
                        )
                    {
                        folder_child_rows.push(row);
                    }
                }
                if !folder_child_rows.is_empty() {
                    session_list = session_list.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(TREE_RAIL_ROW_GAP_PX))
                            .min_w_0()
                            .flex_shrink_0()
                            .ml(px(TREE_RAIL_MARGIN_LEFT_PX))
                            .pl(px(TREE_RAIL_PADDING_LEFT_PX))
                            .border_l_1()
                            .border_color(rgb(colors.border_subtle))
                            .children(folder_child_rows),
                    );
                }
            }
        }
    }

    for evicted in buddies_state.sprites.drain_droppable_custom_images() {
        cx.drop_image(evicted, Some(window));
    }

    if visible_session_count == 0 {
        session_list = session_list.child(super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "sidebar-empty-state",
                heading: None,
                body: SharedString::from("No active Sessions. Press ⌘N or click +."),
                action_id: "sidebar-empty-new-session-button",
                action_label: "New Session",
                action_tooltip: "Start a new local interactive Terminal Session (⌘N)",
                action_border_color: None,
            },
            colors,
            |shell, window, cx| shell.spawn_new_session(window, cx),
            cx,
        ));
    }

    if !menu_items.is_empty() || !app_menu_items.is_empty() {
        let mut menu_stack = div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .when(bypass_sidebar_scroll, |el| el.px_2().pb_2())
            .child(
                div()
                    .id("sidebar-menu-divider")
                    .flex_shrink_0()
                    .h(px(1.0))
                    .mx_1()
                    .my_1()
                    .bg(rgb(colors.border_subtle)),
            );
        for item in menu_items.iter().chain(app_menu_items.iter()) {
            menu_stack = menu_stack.child(render_expanded_sidebar_menu_card(item, colors, cx));
        }
        session_list = session_list.child(menu_stack);
    }

    let brand_card = div()
        .id("sidebar-brand-card")
        .flex_shrink_0()
        .w_full()
        .h(px(theme::PANEL_HEADER_HEIGHT_PX))
        .px_3()
        .rounded(px(theme::INSET_CARD_RADIUS_PX))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(super::render_product_logo_badge(colors))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_primary))
                .child(crate::APP_DISPLAY_NAME),
        );

    let sessions_sub_bar = div()
        .id("sidebar-sessions-sub-bar")
        .flex_shrink_0()
        .w_full()
        .h(px(theme::ROW2_SUB_BAR_HEIGHT_PX))
        .px_3()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .overflow_hidden()
                .child(render_sessions_icon(colors.accent_primary, 14.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .whitespace_nowrap()
                        .child("Sessions"),
                )
                .child(
                    div()
                        .font_family(DEFAULT_TERMINAL_FONT_FAMILY)
                        .text_size(px(10.5))
                        .text_color(rgb(colors.text_muted))
                        .whitespace_nowrap()
                        .child(format!("{visible_session_count}")),
                ),
        )
        .child(
            div()
                .id("new-session-button")
                .flex_shrink_0()
                .w(px(SESSIONS_HEADER_BUTTON_HEIGHT_PX))
                .h(px(SESSIONS_HEADER_BUTTON_HEIGHT_PX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(rgba(theme::accent_soft_rgba(colors)))
                .border_1()
                .border_color(rgba(theme::accent_card_border_rgba(colors)))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.accent_primary))
                })
                .tooltip(simple_tooltip_builder(quick_new_tooltip, colors))
                .cursor_pointer()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(colors.accent_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        shell.open_sidebar_context_menu(
                            SidebarContextMenuTarget::QuickOpenLauncher,
                            event.position,
                            window,
                            cx,
                        );
                    }),
                )
                .child("+"),
        );

    let drag_ghost_card = active_visual_drag.and_then(|drag| {
        let top_y_px = drag_ghost_top_y_px(drag.current_y_px, previous_list_origin_y);
        match &drag.source {
            SidebarDragSource::Session(session_id) => {
                let session = controller.session(*session_id)?;
                let buddy_visual = projected_buddies
                    .iter()
                    .find(|buddy| buddy.session_id == *session_id)
                    .and_then(|buddy| resolve_buddy_visual(buddy, &mut buddies_state.sprites));
                Some(render_drag_ghost_card(
                    SharedString::from(session.title.clone()),
                    buddy_visual,
                    top_y_px,
                    colors,
                ))
            }
            SidebarDragSource::Folder(folder_id) => {
                let folder = controller.folder(folder_id)?;
                Some(render_drag_ghost_card(
                    SharedString::from(folder.name.clone()),
                    None,
                    top_y_px,
                    colors,
                ))
            }
        }
    });

    let sessions_card = div()
        .id("sidebar-sessions-card")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .rounded(px(theme::INSET_CARD_RADIUS_PX))
        .border_1()
        .border_color(rgba(theme::sidebar_card_border_rgba(colors)))
        .bg(rgb(colors.bg_panel))
        .overflow_hidden()
        .flex()
        .flex_row()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .child(sessions_sub_bar)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(session_list)
                        .when_some(drag_ghost_card, |el, ghost| el.child(ghost)),
                )
                .when(!ecosystem_badges.is_empty(), |el| {
                    el.child(render_expanded_ecosystem_status_strip(
                        ecosystem_badges,
                        colors,
                    ))
                }),
        );

    div()
        .flex_shrink_0()
        .w(px(theme::SIDEBAR_WIDTH_PX))
        .h_full()
        .min_h_0()
        .gap(px(theme::INSET_CANVAS_GAP_PX))
        .flex()
        .flex_col()
        .bg(rgb(colors.canvas_bg))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                shell.open_sidebar_context_menu(
                    SidebarContextMenuTarget::PanelBackground,
                    event.position,
                    window,
                    cx,
                );
            }),
        )
        .child(brand_card)
        .child(sessions_card)
        .child(render_shortcut_strip(colors, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use owo_mux_core::{
        CockpitController, Host, HostId, SessionId, SessionStatus, ThemeColors, ThemePreset,
    };

    use super::{
        SESSION_DRAG_THRESHOLD_PX, SHORTCUT_STRIP_ITEMS, SIDEBAR_BUDDY_BUTTON_SIZE_PX,
        SessionDragReorderState, SessionItemPalette, SidebarAvatarContent,
        ShortcutStripAction, SidebarDisplayGroup, SidebarDisplayItem, SidebarDragSource,
        SidebarDropTarget, SidebarItemSpan, SidebarSpanKind, aggregate_folder_status,
        build_sidebar_display_items, build_sidebar_row_subtitle, compute_sidebar_drop_target,
        compute_sidebar_folder_drop_target, count_sidebar_sessions, drop_slot_to_target_index,
        format_expanded_session_error_tooltip, format_quick_new_session_tooltip,
        group_sidebar_display_items, is_local_host_target, normalize_sidebar_note,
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
        assert_eq!(session_status_label(SessionStatus::Stopped), Some("idle"));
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
            Some("  running tests \n now  "),
            None,
            colors,
        );
        let texts: Vec<&str> = remote_full
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(texts, vec!["42%"]);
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
        assert!(texts.iter().all(|seg| !seg.contains('⚡')));
        assert_eq!(remote_full.segments[0].color, colors.context_warn);
        assert_eq!(remote_full.note.as_deref(), Some("running tests now"));
        assert!(!remote_full.note_is_error);

        let working_context =
            build_sidebar_row_subtitle(SessionStatus::Running, Some(42), None, None, colors);
        let working_texts: Vec<&str> = working_context
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(working_texts, vec!["working", "42%"]);

        let low_context =
            build_sidebar_row_subtitle(SessionStatus::Stopped, Some(15), None, None, colors);
        let low_texts: Vec<&str> = low_context
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(low_texts, vec!["idle", "15%"]);
        assert_eq!(low_context.segments[0].color, colors.text_muted);
        assert_eq!(low_context.segments[1].color, colors.status_running);

        let error_context = build_sidebar_row_subtitle(
            SessionStatus::Error,
            Some(92),
            Some("   "),
            None,
            colors,
        );
        let error_texts: Vec<&str> = error_context
            .segments
            .iter()
            .map(|seg| seg.text.as_ref())
            .collect();
        assert_eq!(error_texts, vec!["error", "92%"]);
        assert_eq!(error_context.segments[0].color, colors.status_error);
        assert_eq!(error_context.segments[1].color, colors.status_error);
        assert_eq!(error_context.note, None);
        assert!(!error_context.note_is_error);

        let long_err = "ssh: connect to host mini port 22: Operation timed out while attaching to tmux session owo-mux";
        let errored_with_msg = build_sidebar_row_subtitle(
            SessionStatus::Error,
            None,
            Some("stale buddy note"),
            Some(long_err),
            colors,
        );
        assert!(errored_with_msg.note_is_error);
        let summary = errored_with_msg.note.as_deref().unwrap_or("");
        assert!(summary.ends_with('…'));
        assert!(summary.starts_with("ssh: connect to host mini port 22:"));
        assert!(summary.chars().count() <= super::SIDEBAR_ERROR_SUMMARY_MAX_CHARS + 1);

        assert_eq!(
            format_expanded_session_error_tooltip(SessionStatus::Running, "mini", Some("ignored")),
            None
        );
        assert_eq!(
            format_expanded_session_error_tooltip(SessionStatus::Error, "mini", Some(long_err))
                .as_deref(),
            Some("Error (mini)\nssh: connect to host mini port 22: Operation timed out while attaching to tmux session owo-mux")
        );
        assert_eq!(
            format_expanded_session_error_tooltip(SessionStatus::Error, "local", None).as_deref(),
            Some("Error (local)\nSession exited with an error")
        );
    }

    #[test]
    fn default_spawn_host_and_quick_new_session_tooltip_resolve_active_and_local_hosts()
    -> Result<(), owo_mux_core::CoreError> {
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
    fn shortcut_strip_items_consolidate_all_five_shortcuts_onto_one_single_line()
    -> Result<(), owo_mux_core::CoreError> {
        let keys: Vec<&str> = SHORTCUT_STRIP_ITEMS
            .iter()
            .map(|item| item.key_label)
            .collect();
        assert_eq!(keys, vec!["⌘↑↓", "⌘N", "⌘K", "⌘S", "⌘R"]);
        for key in &keys {
            assert!(!key.contains("1..9"));
            assert!(!key.contains("⇧U"));
        }

        let actions: Vec<Option<ShortcutStripAction>> = SHORTCUT_STRIP_ITEMS
            .iter()
            .map(|item| item.action)
            .collect();
        assert_eq!(
            actions,
            vec![
                None,
                Some(ShortcutStripAction::NewSession),
                Some(ShortcutStripAction::ToggleCommandPalette),
                Some(ShortcutStripAction::ToggleSystemMonitor),
                Some(ShortcutStripAction::ReloadAll),
            ]
        );

        let tooltips: Vec<&str> = SHORTCUT_STRIP_ITEMS
            .iter()
            .map(|item| item.tooltip)
            .collect();
        assert_eq!(
            tooltips,
            vec![
                "Switch Sessions (⌘↑↓)",
                "New Session (⌘N)",
                "Search & Commands (⌘K)",
                "System Monitor (⌘S)",
                "Reload All (⌘R)",
            ]
        );

        assert!(SHORTCUT_STRIP_ITEMS[0].highlighted);
        for item in &SHORTCUT_STRIP_ITEMS[1..] {
            assert!(!item.highlighted);
        }

        let unique_ids: HashSet<&str> = SHORTCUT_STRIP_ITEMS.iter().map(|item| item.id).collect();
        assert_eq!(unique_ids.len(), SHORTCUT_STRIP_ITEMS.len());
        assert!(unique_ids.iter().all(|id| !id.is_empty()));

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;
        let strip_start = sidebar_prod
            .find("fn render_shortcut_strip(")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_shortcut_strip")
            })?;
        let strip_end = sidebar_prod[strip_start..]
            .find("\n/// Pure geometric icon variant")
            .map(|offset| strip_start + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing end of render_shortcut_strip")
            })?;
        let strip_body = &sidebar_prod[strip_start..strip_end];
        assert!(strip_body.contains(".rounded(px(6.0))"));
        assert!(strip_body.contains(".whitespace_nowrap()"));
        assert!(strip_body.contains(".flex_shrink_0()"));
        assert!(!strip_body.contains(".rounded_full()"));
        assert!(!strip_body.contains(".truncate()"));
        assert!(!sidebar_prod.contains("render_sidebar_footer_controls("));
        Ok(())
    }

    #[test]
    fn buddy_sprite_slot_renders_bare_24px_without_icon_box() {
        assert_eq!(SIDEBAR_BUDDY_BUTTON_SIZE_PX, BUDDY_SPRITE_LOGICAL_PX);
        assert_eq!(BUDDY_SPRITE_LOGICAL_PX, 24.0);
        const {
            assert!(theme::SIDEBAR_META_FONT_PX == 11.0);
            assert!(theme::SIDEBAR_META_LINE_HEIGHT_PX == 14.0);
            assert!(theme::SIDEBAR_BUDDY_STATUS_DOT_PX == 9.0);
        }
    }

    #[test]
    fn session_monogram_initial_handles_normal_whitespace_empty_lowercase_and_unicode() {
        assert_eq!(super::session_monogram_initial("Backend API"), "B");
        assert_eq!(super::session_monogram_initial("  alpha"), "A");
        assert_eq!(super::session_monogram_initial("\t\nzed  "), "Z");
        assert_eq!(super::session_monogram_initial(""), "?");
        assert_eq!(super::session_monogram_initial("   \t\n  "), "?");
        assert_eq!(super::session_monogram_initial("école"), "É");
        assert_eq!(super::session_monogram_initial("ßeta"), "SS");
        assert_eq!(super::session_monogram_initial("🚀 launch"), "🚀");
    }

    #[test]
    fn resolve_sidebar_avatar_content_switches_between_vector_buddy_and_monogram_tile() {
        assert_eq!(
            super::resolve_sidebar_avatar_content(true, "Backend API"),
            SidebarAvatarContent::VectorBuddy
        );
        assert_eq!(
            super::resolve_sidebar_avatar_content(false, "backend api"),
            SidebarAvatarContent::MonogramTile("B".to_string())
        );
        assert_eq!(
            super::resolve_sidebar_avatar_content(false, "   "),
            SidebarAvatarContent::MonogramTile("?".to_string())
        );
    }

    #[test]
    fn session_item_palette_prioritizes_error_then_attention_then_active_picker_then_idle() {
        let colors = ThemeColors::resolve(ThemePreset::MonochromeDark, Some(0x22D3EE));
        assert_eq!(
            resolve_session_item_palette(true, true, SessionStatus::Error, false, colors),
            SessionItemPalette {
                border_rgba: Some(super::opaque_rgba(colors.status_error)),
                bg_rgba: theme::accent_soft_rgba(colors),
            }
        );
        assert_eq!(
            resolve_session_item_palette(true, false, SessionStatus::NeedsAttention, false, colors),
            SessionItemPalette {
                border_rgba: Some(theme::accent_card_border_rgba(colors)),
                bg_rgba: theme::accent_soft_rgba(colors),
            }
        );
        assert_eq!(
            resolve_session_item_palette(true, true, SessionStatus::NeedsAttention, false, colors),
            SessionItemPalette {
                border_rgba: Some(super::opaque_rgba(colors.status_attention)),
                bg_rgba: theme::accent_soft_rgba(colors),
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
                border_rgba: Some(super::opaque_rgba(colors.status_attention)),
                bg_rgba: super::opaque_rgba(colors.bg_panel),
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, true, SessionStatus::Running, true, colors),
            SessionItemPalette {
                border_rgba: Some(super::opaque_rgba(colors.status_attention)),
                bg_rgba: super::opaque_rgba(colors.bg_panel),
            }
        );
        assert_eq!(
            resolve_session_item_palette(true, false, SessionStatus::Running, false, colors),
            SessionItemPalette {
                border_rgba: Some(theme::accent_card_border_rgba(colors)),
                bg_rgba: theme::accent_soft_rgba(colors),
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Running, true, colors),
            SessionItemPalette {
                border_rgba: Some(theme::accent_card_border_rgba(colors)),
                bg_rgba: super::opaque_rgba(colors.bg_panel),
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Error, false, colors),
            SessionItemPalette {
                border_rgba: Some(super::opaque_rgba(colors.status_error)),
                bg_rgba: super::opaque_rgba(colors.bg_panel),
            }
        );
        assert_eq!(
            resolve_session_item_palette(false, false, SessionStatus::Running, false, colors),
            SessionItemPalette {
                border_rgba: None,
                bg_rgba: super::opaque_rgba(colors.bg_panel),
            }
        );
        assert_eq!(
            super::composite_rgba_over_rgb(super::opaque_rgba(colors.bg_panel), colors.canvas_bg),
            colors.bg_panel
        );
        assert_ne!(
            super::composite_rgba_over_rgb(theme::accent_soft_rgba(colors), colors.bg_panel),
            colors.bg_panel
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
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(1),
                    session_index: 0,
                    folder_id: None,
                },
                top_y_px: 100.0,
                bottom_y_px: 144.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(2),
                    session_index: 1,
                    folder_id: None,
                },
                top_y_px: 150.0,
                bottom_y_px: 194.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(3),
                    session_index: 2,
                    folder_id: None,
                },
                top_y_px: 200.0,
                bottom_y_px: 244.0,
            },
        ];

        let mut drag =
            SessionDragReorderState::begin(SessionId::new(1), 0, 120.0).ok_or_else(|| {
                "expected finite press coordinate to initialize drag state".to_string()
            })?;
        assert!(!drag.is_dragging);
        assert_eq!(drag.active_drop_target(), None);

        assert!(!drag.update_pointer(124.9, &spans, 3));
        assert!(!drag.is_dragging);
        assert_eq!(drag.active_drop_target(), None);

        assert!(!drag.update_pointer(115.1, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(!drag.update_pointer(f32::NAN, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(drag.update_pointer(125.0, &spans, 3));
        assert!(drag.is_dragging);
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertBefore {
                display_slot: 1,
                session_slot_index: 1,
                target_folder_id: None,
            })
        );

        assert!(!drag.update_pointer(124.0, &spans, 3));
        assert!(drag.update_pointer(121.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertBefore {
                display_slot: 0,
                session_slot_index: 0,
                target_folder_id: None,
            })
        );

        assert!(drag.update_pointer(172.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::GroupWithSession(SessionId::new(2)))
        );

        assert!(drag.update_pointer(240.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertBefore {
                display_slot: 3,
                session_slot_index: 3,
                target_folder_id: None,
            })
        );
        Ok(())
    }

    #[test]
    fn sidebar_drop_target_resolves_edges_center_grouping_folder_headers_and_unfolding() {
        let spans = vec![
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-1".into(),
                },
                top_y_px: 40.0,
                bottom_y_px: 70.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(1),
                    session_index: 0,
                    folder_id: Some("folder-1".into()),
                },
                top_y_px: 74.0,
                bottom_y_px: 114.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(2),
                    session_index: 1,
                    folder_id: None,
                },
                top_y_px: 120.0,
                bottom_y_px: 160.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(3),
                    session_index: 2,
                    folder_id: None,
                },
                top_y_px: 164.0,
                bottom_y_px: 204.0,
            },
        ];

        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 55.0, &spans, 3),
            Some(SidebarDropTarget::IntoFolder("folder-1".into()))
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 90.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 1,
                session_slot_index: 0,
                target_folder_id: Some("folder-1".into()),
            })
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 100.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 2,
                session_slot_index: 1,
                target_folder_id: Some("folder-1".into()),
            })
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 170.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 3,
                session_slot_index: 2,
                target_folder_id: None,
            })
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 184.0, &spans, 3),
            Some(SidebarDropTarget::GroupWithSession(SessionId::new(3)))
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 198.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 4,
                session_slot_index: 3,
                target_folder_id: None,
            })
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(1), 250.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 4,
                session_slot_index: 3,
                target_folder_id: None,
            })
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(2), 140.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 3,
                session_slot_index: 2,
                target_folder_id: None,
            })
        );

        assert_eq!(drop_slot_to_target_index(1, 0, 4), Some(0));
        assert_eq!(drop_slot_to_target_index(1, 1, 4), None);
        assert_eq!(drop_slot_to_target_index(1, 2, 4), None);
        assert_eq!(drop_slot_to_target_index(1, 3, 4), Some(2));
        assert_eq!(drop_slot_to_target_index(1, 4, 4), Some(3));
        assert_eq!(drop_slot_to_target_index(0, 0, 0), None);
        assert_eq!(drop_slot_to_target_index(5, 0, 4), None);

        let degenerate = vec![SidebarItemSpan {
            kind: SidebarSpanKind::SessionRow {
                session_id: SessionId::new(1),
                session_index: 0,
                folder_id: None,
            },
            top_y_px: 0.0,
            bottom_y_px: 0.0,
        }];
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(1), 200.0, &degenerate, 2),
            None
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(1), 200.0, &[], 2),
            None
        );
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(1), f32::NAN, &spans, 3),
            None
        );

        // Dragging above the top folder header aligns the drop bar with the first root session slot
        // (below all folders) rather than painting a misleading bar above the folder section.
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(3), 10.0, &spans, 3),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 2,
                session_slot_index: 1,
                target_folder_id: None,
            })
        );

        // When every session lives inside folders (no root sessions yet), dragging above the top
        // folder header targets the bottom root-session slot below all folders.
        let folders_only_spans = vec![
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-1".into(),
                },
                top_y_px: 40.0,
                bottom_y_px: 70.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(1),
                    session_index: 0,
                    folder_id: Some("folder-1".into()),
                },
                top_y_px: 74.0,
                bottom_y_px: 114.0,
            },
        ];
        assert_eq!(
            compute_sidebar_drop_target(SessionId::new(1), 10.0, &folders_only_spans, 1),
            Some(SidebarDropTarget::InsertBefore {
                display_slot: 2,
                session_slot_index: 1,
                target_folder_id: None,
            })
        );
    }

    #[test]
    fn folder_drag_reorder_requires_five_pixel_threshold_and_suppresses_adjacent_noops()
    -> Result<(), String> {
        assert_eq!(SessionDragReorderState::begin_folder("", 0, 120.0), None);
        assert_eq!(SessionDragReorderState::begin_folder("   ", 0, 120.0), None);
        assert_eq!(
            SessionDragReorderState::begin_folder("folder-1", 0, f32::NAN),
            None
        );
        assert_eq!(
            SessionDragReorderState::begin_folder("folder-1", 0, f32::INFINITY),
            None
        );

        let spans = vec![
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-1".into(),
                },
                top_y_px: 40.0,
                bottom_y_px: 70.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(1),
                    session_index: 0,
                    folder_id: Some("folder-1".into()),
                },
                top_y_px: 74.0,
                bottom_y_px: 114.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(2),
                    session_index: 1,
                    folder_id: Some("folder-1".into()),
                },
                top_y_px: 118.0,
                bottom_y_px: 158.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-2".into(),
                },
                top_y_px: 162.0,
                bottom_y_px: 192.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-3".into(),
                },
                top_y_px: 196.0,
                bottom_y_px: 226.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(3),
                    session_index: 2,
                    folder_id: Some("folder-3".into()),
                },
                top_y_px: 230.0,
                bottom_y_px: 270.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(4),
                    session_index: 3,
                    folder_id: None,
                },
                top_y_px: 274.0,
                bottom_y_px: 314.0,
            },
        ];

        let mut drag = SessionDragReorderState::begin_folder("folder-1", 0, 55.0)
            .ok_or_else(|| "expected finite folder press to initialize drag state".to_string())?;
        assert_eq!(drag.source, SidebarDragSource::Folder("folder-1".into()));
        assert!(!drag.is_dragging);
        assert_eq!(drag.active_drop_target(), None);

        assert!(!drag.update_pointer(59.9, &spans, 3));
        assert!(!drag.is_dragging);
        assert_eq!(drag.active_drop_target(), None);

        assert!(!drag.update_pointer(50.1, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(!drag.update_pointer(f32::NAN, &spans, 3));
        assert!(!drag.is_dragging);

        assert!(drag.update_pointer(60.0, &spans, 3));
        assert!(drag.is_dragging);
        assert!(drag.is_dragging_folder("folder-1"));
        assert!(!drag.is_dragging_folder("folder-2"));
        assert!(!drag.is_dragging_session(SessionId::new(1)));
        assert_eq!(drag.active_drop_target(), None);

        assert!(drag.update_pointer(180.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertFolderBefore {
                display_slot: 4,
                folder_slot_index: 2,
            })
        );

        assert!(drag.update_pointer(250.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertFolderBefore {
                display_slot: 6,
                folder_slot_index: 3,
            })
        );

        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 20.0, &spans, 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 120.0, &spans, 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 300.0, &spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 6,
                folder_slot_index: 3,
            })
        );

        assert_eq!(
            compute_sidebar_folder_drop_target("folder-2", 1, 50.0, &spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 0,
                folder_slot_index: 0,
            })
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-2", 1, 130.0, &spans, 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-2", 1, 180.0, &spans, 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-2", 1, 260.0, &spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 6,
                folder_slot_index: 3,
            })
        );

        assert_eq!(
            compute_sidebar_folder_drop_target("folder-3", 2, 50.0, &spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 0,
                folder_slot_index: 0,
            })
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-3", 2, 130.0, &spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 3,
                folder_slot_index: 1,
            })
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-3", 2, 180.0, &spans, 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-3", 2, 260.0, &spans, 3),
            None
        );

        let no_root_spans = &spans[..6];
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 260.0, no_root_spans, 3),
            Some(SidebarDropTarget::InsertFolderBefore {
                display_slot: 6,
                folder_slot_index: 3,
            })
        );

        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 200.0, &spans, 1),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, 200.0, &[], 3),
            None
        );
        assert_eq!(
            compute_sidebar_folder_drop_target("folder-1", 0, f32::NAN, &spans, 3),
            None
        );
        Ok(())
    }

    #[test]
    fn sidebar_display_projection_groups_folders_hides_collapsed_children_and_aggregates_status()
    -> Result<(), owo_mux_core::CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let local_id = HostId::new("local");
        let s1 = controller.create_session(&local_id, "api".into(), None)?;
        let s2 = controller.create_session(&local_id, "web".into(), None)?;
        let s3 = controller.create_session(&local_id, "root".into(), None)?;

        let folder = controller.create_folder("Agents")?;
        controller.set_session_folder(s1, Some(&folder.id))?;
        controller.set_session_folder(s2, Some(&folder.id))?;
        controller.set_session_status(s1, SessionStatus::Running)?;
        controller.set_session_status(s2, SessionStatus::Error)?;

        assert_eq!(
            aggregate_folder_status(controller.sessions(), &folder.id),
            (2, Some(SessionStatus::Error), false)
        );
        controller.set_session_status_with_focus(s1, SessionStatus::NeedsAttention, false)?;
        assert_eq!(
            aggregate_folder_status(controller.sessions(), &folder.id),
            (2, Some(SessionStatus::NeedsAttention), true)
        );

        let expanded = build_sidebar_display_items(&controller);
        assert_eq!(expanded.len(), 4);
        assert!(matches!(
            &expanded[0],
            SidebarDisplayItem::FolderHeader {
                folder_id,
                collapsed: false,
                child_count: 2,
                aggregate_status: Some(SessionStatus::NeedsAttention),
                has_unread_attention: true,
                ..
            } if folder_id == &folder.id
        ));
        assert!(matches!(
            &expanded[1],
            SidebarDisplayItem::SessionRow { session_id, folder_id: Some(_), .. } if *session_id == s1
        ));
        assert!(matches!(
            &expanded[2],
            SidebarDisplayItem::SessionRow { session_id, folder_id: Some(_), .. } if *session_id == s2
        ));
        assert!(matches!(
            &expanded[3],
            SidebarDisplayItem::SessionRow { session_id, folder_id: None, .. } if *session_id == s3
        ));

        controller.set_folder_collapsed(&folder.id, true)?;
        let collapsed = build_sidebar_display_items(&controller);
        assert_eq!(collapsed.len(), 2);
        assert!(matches!(
            &collapsed[0],
            SidebarDisplayItem::FolderHeader {
                collapsed: true,
                child_count: 2,
                ..
            }
        ));
        assert!(matches!(
            &collapsed[1],
            SidebarDisplayItem::SessionRow { session_id, folder_id: None, .. } if *session_id == s3
        ));
        Ok(())
    }

    #[test]
    fn sidebar_titles_use_overflow_hidden_without_truncate_or_unread_pills()
    -> Result<(), owo_mux_core::CoreError> {
        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;
        assert!(
            !sidebar_prod.contains("unread-attention-badge"),
            "sidebar header must not render unread-attention-badge"
        );

        let folder_title_idx = sidebar_prod
            .find(".child(name.clone())")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing folder title node"))?;
        let folder_window = &sidebar_prod[folder_title_idx.saturating_sub(140)..folder_title_idx];
        assert!(
            folder_window.contains(".overflow_hidden()")
                && folder_window.contains(".whitespace_nowrap()")
                && !folder_window.contains(".truncate()"),
            "folder title must use overflow_hidden + whitespace_nowrap instead of truncate()"
        );

        let session_title_idx = sidebar_prod
            .find(".child(session.title.clone())")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing session title node")
            })?;
        let session_window =
            &sidebar_prod[session_title_idx.saturating_sub(140)..session_title_idx];
        assert!(
            session_window.contains(".overflow_hidden()")
                && session_window.contains(".whitespace_nowrap()")
                && !session_window.contains(".truncate()"),
            "session title must use overflow_hidden + whitespace_nowrap instead of truncate()"
        );
        Ok(())
    }

    #[test]
    fn sidebar_folder_and_row_layout_contracts_enforce_single_line_flex_and_clean_folder_headers()
    -> Result<(), owo_mux_core::CoreError> {
        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        assert!(
            !sidebar_prod.contains('▤'),
            "expanded folder header must not render the striped '▤' glyph"
        );

        let subtitle_start = sidebar_prod
            .find("fn render_sidebar_row_subtitle(")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_sidebar_row_subtitle")
            })?;
        let subtitle_end = sidebar_prod[subtitle_start..]
            .find("fn render_shortcut_strip(")
            .map(|offset| subtitle_start + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_shortcut_strip")
            })?;
        let subtitle_fn = &sidebar_prod[subtitle_start..subtitle_end];
        assert!(
            !subtitle_fn.contains(".flex_wrap()"),
            "render_sidebar_row_subtitle must not wrap narrow folder subtitles"
        );
        assert!(
            subtitle_fn.contains(".flex_nowrap()")
                && subtitle_fn.contains(".overflow_hidden()")
                && subtitle_fn.contains(".whitespace_nowrap()"),
            "render_sidebar_row_subtitle status_row must stay single-line with flex_nowrap + overflow_hidden + whitespace_nowrap"
        );

        let session_title_idx = sidebar_prod
            .find(".child(session.title.clone())")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing session title node")
            })?;
        let session_title_start = sidebar_prod[..session_title_idx]
            .rfind("div()")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing session title div() start")
            })?;
        let session_title_window = &sidebar_prod[session_title_start..session_title_idx];
        assert!(
            session_title_window.contains(".w_full()")
                && session_title_window.contains(".min_w_0()")
                && session_title_window.contains(".text_size(px(SIDEBAR_TITLE_FONT_PX))")
                && session_title_window.contains(".line_height(px(SIDEBAR_TITLE_LINE_HEIGHT_PX))")
                && session_title_window.contains(".overflow_hidden()")
                && session_title_window.contains(".whitespace_nowrap()")
                && !session_title_window.contains(".text_sm()")
                && !session_title_window.contains(".truncate()"),
            "session title_element must use explicit w_full + min_w_0 + compact 13/17 px line box"
        );

        let title_col_idx = sidebar_prod
            .find("let title_column = div()")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing title_column definition")
            })?;
        let title_col_window =
            &sidebar_prod[title_col_idx..(title_col_idx + 220).min(sidebar_prod.len())];
        assert!(
            title_col_window.contains(".overflow_hidden()"),
            "title_column must clip horizontal overflow cleanly"
        );

        let folder_header_idx =
            sidebar_prod
                .find("let folder_header = div()")
                .ok_or_else(|| {
                    owo_mux_core::CoreError::backend("test", "missing folder_header definition")
                })?;
        let folder_header_window =
            &sidebar_prod[folder_header_idx..(folder_header_idx + 260).min(sidebar_prod.len())];
        assert!(
            folder_header_window.contains(".w_full()")
                && folder_header_window.contains(".flex_shrink_0()"),
            "folder_header must set w_full + flex_shrink_0 inside scrollable session_list"
        );

        let expanded_row_idx = sidebar_prod.find("let row = div()").ok_or_else(|| {
            owo_mux_core::CoreError::backend("test", "missing expanded session row definition")
        })?;
        let expanded_row_window =
            &sidebar_prod[expanded_row_idx..(expanded_row_idx + 900).min(sidebar_prod.len())];
        assert!(
            expanded_row_window.contains(".w_full()")
                && expanded_row_window.contains(".h(px(SIDEBAR_SESSION_ROW_HEIGHT_PX))")
                && expanded_row_window.contains(".flex_shrink_0()")
                && expanded_row_window.contains(".overflow_hidden()")
                && expanded_row_window.contains(".py_1()")
                && expanded_row_window.contains(".border_1()")
                && !expanded_row_window.contains(".py_0p5()"),
            "expanded session row must set w_full + fixed SIDEBAR_SESSION_ROW_HEIGHT_PX + flex_shrink_0 + overflow_hidden + py_1 + border_1"
        );

        assert!(
            !sidebar_prod.contains(".ml_2()\n                            .pl_1p5()\n                            .border_l_1()"),
            "expanded folder children must not use an individual Display::Block wrapper per row"
        );
        assert!(
            !sidebar_prod.contains("format_sidebar_subagent_badge")
                && !sidebar_prod.contains("subagent_badge")
                && !sidebar_prod.contains("active_subagents")
                && !sidebar_prod.contains("\\u{26a1}")
                && !sidebar_prod.contains('⚡'),
            "expanded session row must not render active subagent count"
        );
        assert!(
            !sidebar_prod.contains("resolve_subagent_badge_bg_color"),
            "expanded session row must not keep unused resolve_subagent_badge_bg_color helper"
        );
        assert!(
            !sidebar_prod.contains("HOST_BADGE_MAX_WIDTH_PX")
                && !sidebar_prod.contains("resolve_host_badge_bg_color("),
            "expanded session row must not render inline Host tag badge"
        );
        let expanded_group_idx = sidebar_prod
            .find(".children(folder_child_rows)")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing expanded folder_child_rows mount")
            })?;
        let expanded_group_start = sidebar_prod[..expanded_group_idx]
            .rfind("div()")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend(
                    "test",
                    "missing expanded folder children container div() start",
                )
            })?;
        let expanded_group_window = &sidebar_prod[expanded_group_start..expanded_group_idx];
        assert!(
            expanded_group_window.contains(".flex()")
                && expanded_group_window.contains(".flex_col()")
                && !expanded_group_window.contains(".w_full()")
                && expanded_group_window.contains(".min_w_0()")
                && expanded_group_window.contains(".flex_shrink_0()")
                && expanded_group_window.contains(".border_l_1()"),
            "expanded folder children container must be a flex_col min_w_0 (no w_full overflow) flex_shrink_0 continuous border_l_1 rail"
        );
        Ok(())
    }

    #[test]
    fn group_sidebar_display_items_groups_consecutive_folder_children_and_preserves_display_indices()
     {
        assert!(group_sidebar_display_items(&[]).is_empty());

        let items = vec![
            SidebarDisplayItem::FolderHeader {
                folder_id: "folder-a".into(),
                name: "Alpha".into(),
                collapsed: false,
                child_count: 2,
                aggregate_status: Some(SessionStatus::Running),
                has_unread_attention: false,
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(10),
                session_index: 0,
                folder_id: Some("folder-a".into()),
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(11),
                session_index: 1,
                folder_id: Some("folder-a".into()),
            },
            SidebarDisplayItem::FolderHeader {
                folder_id: "folder-b".into(),
                name: "Beta".into(),
                collapsed: true,
                child_count: 1,
                aggregate_status: Some(SessionStatus::NeedsAttention),
                has_unread_attention: true,
            },
            SidebarDisplayItem::FolderHeader {
                folder_id: "folder-c".into(),
                name: "Gamma".into(),
                collapsed: false,
                child_count: 1,
                aggregate_status: Some(SessionStatus::Stopped),
                has_unread_attention: false,
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(12),
                session_index: 2,
                folder_id: Some("folder-c".into()),
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(13),
                session_index: 3,
                folder_id: None,
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(14),
                session_index: 4,
                folder_id: None,
            },
        ];

        let grouped = group_sidebar_display_items(&items);
        assert_eq!(grouped.len(), 7);
        assert_eq!(
            grouped[0],
            SidebarDisplayGroup::Single {
                display_index: 0,
                item: &items[0],
            }
        );
        assert_eq!(
            grouped[1],
            SidebarDisplayGroup::FolderChildren {
                folder_id: "folder-a",
                children: vec![(1, &items[1]), (2, &items[2])],
            }
        );
        assert_eq!(
            grouped[2],
            SidebarDisplayGroup::Single {
                display_index: 3,
                item: &items[3],
            }
        );
        assert_eq!(
            grouped[3],
            SidebarDisplayGroup::Single {
                display_index: 4,
                item: &items[4],
            }
        );
        assert_eq!(
            grouped[4],
            SidebarDisplayGroup::FolderChildren {
                folder_id: "folder-c",
                children: vec![(5, &items[5])],
            }
        );
        assert_eq!(
            grouped[5],
            SidebarDisplayGroup::Single {
                display_index: 6,
                item: &items[6],
            }
        );
        assert_eq!(
            grouped[6],
            SidebarDisplayGroup::Single {
                display_index: 7,
                item: &items[7],
            }
        );

        let adjacent_distinct = vec![
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(20),
                session_index: 0,
                folder_id: Some("folder-x".into()),
            },
            SidebarDisplayItem::SessionRow {
                session_id: SessionId::new(21),
                session_index: 1,
                folder_id: Some("folder-y".into()),
            },
        ];
        let distinct_groups = group_sidebar_display_items(&adjacent_distinct);
        assert_eq!(
            distinct_groups,
            vec![
                SidebarDisplayGroup::FolderChildren {
                    folder_id: "folder-x",
                    children: vec![(0, &adjacent_distinct[0])],
                },
                SidebarDisplayGroup::FolderChildren {
                    folder_id: "folder-y",
                    children: vec![(1, &adjacent_distinct[1])],
                },
            ]
        );
    }

    #[test]
    fn empty_folder_auto_prunes_when_last_session_leaves_and_folder_header_has_hold_to_close_button()
    -> Result<(), owo_mux_core::CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let local_id = HostId::new("local");
        let s1 = controller.create_session(&local_id, "agent".into(), None)?;
        let folder = controller.create_folder("Scratch")?;
        controller.set_session_folder(s1, Some(&folder.id))?;
        controller.set_session_folder(s1, None)?;

        let pruned_items = build_sidebar_display_items(&controller);
        assert_eq!(pruned_items.len(), 1);
        assert!(matches!(
            &pruned_items[0],
            SidebarDisplayItem::SessionRow { session_id, folder_id: None, .. } if *session_id == s1
        ));

        let fresh_folder = controller.create_folder("Fresh")?;
        let expanded_items = build_sidebar_display_items(&controller);
        assert_eq!(expanded_items.len(), 2);
        assert!(matches!(
            &expanded_items[0],
            SidebarDisplayItem::FolderHeader {
                folder_id,
                name,
                collapsed: false,
                child_count: 0,
                aggregate_status: None,
                has_unread_attention: false,
            } if folder_id == &fresh_folder.id && name == "Fresh"
        ));

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;
        let close_idx = sidebar_prod.find("close-folder-").ok_or_else(|| {
            owo_mux_core::CoreError::backend("test", "missing folder hold-to-close button")
        })?;
        let close_window: String = sidebar_prod[close_idx..].chars().take(6000).collect();
        assert!(close_window.contains(".rounded_md()"));
        assert!(close_window.contains("render_close_hold_radial_ring("));
        assert!(close_window.contains("cx.stop_propagation()"));
        assert!(close_window.contains("shell.begin_close_button_press"));
        assert!(close_window.contains("CloseHoldTarget::Folder("));
        assert!(close_window.contains("shell.finish_close_button_release"));
        assert!(close_window.contains("shell.cancel_close_button_hold"));
        assert!(close_window.contains("render_close_icon("));
        Ok(())
    }

    #[test]
    fn attention_breathing_helpers_modulate_outlines_and_preserve_non_attention_states() {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let running_palette =
            resolve_session_item_palette(true, false, SessionStatus::Running, false, colors);
        assert_eq!(
            super::apply_attention_breathing_palette(
                running_palette,
                7,
                true,
                false,
                SessionStatus::Running,
                1_200,
                colors,
            ),
            running_palette
        );
        let stopped_palette =
            resolve_session_item_palette(false, false, SessionStatus::Stopped, false, colors);
        assert_eq!(
            super::apply_attention_breathing_palette(
                stopped_palette,
                7,
                false,
                false,
                SessionStatus::Stopped,
                1_200,
                colors,
            ),
            stopped_palette
        );

        let active_focused_attention =
            resolve_session_item_palette(true, false, SessionStatus::NeedsAttention, false, colors);
        assert_eq!(
            active_focused_attention,
            SessionItemPalette {
                border_rgba: Some(theme::accent_card_border_rgba(colors)),
                bg_rgba: theme::accent_soft_rgba(colors),
            }
        );
        for t in (0..12_000u64).step_by(50) {
            assert_eq!(
                super::apply_attention_breathing_palette(
                    active_focused_attention,
                    2,
                    true,
                    false,
                    SessionStatus::NeedsAttention,
                    t,
                    colors,
                ),
                active_focused_attention,
                "active focused NeedsAttention session without unread_attention must stay steady Satin Brass"
            );
        }

        let attention_base = resolve_session_item_palette(
            false,
            false,
            SessionStatus::NeedsAttention,
            false,
            colors,
        );
        let mut saw_attention_rest = false;
        let mut saw_attention_bright = false;
        let dim_attention = theme::blend_rgb(colors.border_subtle, colors.status_attention, 0.35);
        for t in (0..12_000u64).step_by(50) {
            let modulated = super::apply_attention_breathing_palette(
                attention_base,
                2,
                false,
                false,
                SessionStatus::NeedsAttention,
                t,
                colors,
            );
            if modulated.border_rgba == Some(super::opaque_rgba(dim_attention)) {
                saw_attention_rest = true;
                assert_eq!(modulated.bg_rgba, attention_base.bg_rgba);
            }
            if modulated.border_rgba == Some(super::opaque_rgba(colors.status_attention)) {
                saw_attention_bright = true;
            }
        }
        assert!(
            saw_attention_rest,
            "expected resting dim-amber outline during organic pause"
        );
        assert!(
            saw_attention_bright,
            "expected peak full-attention outline during organic breath"
        );

        let error_base =
            resolve_session_item_palette(false, false, SessionStatus::Error, false, colors);
        let mut saw_error_rest = false;
        let mut saw_error_bright = false;
        let mut saw_phase_difference = false;
        let dim_error = theme::blend_rgb(colors.border_subtle, colors.status_error, 0.35);
        for t in (0..12_000u64).step_by(50) {
            let modulated_a = super::apply_attention_breathing_palette(
                error_base,
                7,
                false,
                false,
                SessionStatus::Error,
                t,
                colors,
            );
            let modulated_b = super::apply_attention_breathing_palette(
                error_base,
                19,
                false,
                false,
                SessionStatus::Error,
                t,
                colors,
            );
            if modulated_a.border_rgba == Some(super::opaque_rgba(dim_error)) {
                saw_error_rest = true;
                assert_eq!(modulated_a.bg_rgba, error_base.bg_rgba);
            }
            if modulated_a.border_rgba == Some(super::opaque_rgba(colors.status_error)) {
                saw_error_bright = true;
            }
            if modulated_a.border_rgba != modulated_b.border_rgba {
                saw_phase_difference = true;
            }
        }
        assert!(
            saw_error_rest,
            "expected resting dim-red outline during organic error pause"
        );
        assert!(
            saw_error_bright,
            "expected peak full-error red outline during organic error breath"
        );
        assert!(
            saw_phase_difference,
            "expected distinct sessions to breathe with independent SplitMix64 phases"
        );
    }

    #[test]
    fn sidebar_menu_subtitles_and_icons_cover_all_targets_and_integrate_into_session_list()
    -> Result<(), owo_mux_core::CoreError> {
        use std::path::PathBuf;

        use owo_mux_core::SidebarMenuTarget;

        assert_eq!(
            super::sidebar_menu_item_subtitle(&SidebarMenuTarget::ActiveArtifact {
                path: PathBuf::from("/workspace/report.html"),
                title: "Audit Report".into(),
            }),
            "menu · artifact"
        );
        assert_eq!(
            super::sidebar_menu_item_subtitle(&SidebarMenuTarget::ConfiguredApp {
                app_id: "viewer".into(),
            }),
            "app · launcher"
        );

        assert_eq!(
            super::sidebar_menu_icon_kind(&SidebarMenuTarget::ActiveArtifact {
                path: PathBuf::from("/workspace/report.html"),
                title: "Audit Report".into(),
            }),
            super::SidebarMenuIconKind::DocumentPage
        );
        assert_eq!(
            super::sidebar_menu_icon_kind(&SidebarMenuTarget::ConfiguredApp {
                app_id: "viewer".into(),
            }),
            super::SidebarMenuIconKind::AppWindow
        );

        const {
            assert!(super::SIDEBAR_BUDDY_BUTTON_SIZE_PX == 24.0);
        }

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;
        assert!(
            !sidebar_prod.contains("sidebar-menus-section"),
            "pinned bottom Expanded MENUS shelf must be removed"
        );
        assert!(
            !sidebar_prod.contains("sidebar-condensed-menus-section"),
            "pinned bottom Condensed MENUS shelf must be removed"
        );
        assert!(
            !sidebar_prod.contains(".child(\"MENUS\")"),
            "MENUS heading text must not be rendered"
        );
        assert!(
            !sidebar_prod.contains(".child(\"APPS\")"),
            "APPS heading text must not be rendered"
        );
        assert!(
            sidebar_prod.contains("sidebar-menu-divider"),
            "Expanded session_list must include subtle thin menu divider"
        );
        assert!(
            sidebar_prod.contains(".child(\"›\")"),
            "Expanded menu card must render a subtle trailing › chevron"
        );
        assert!(
            !sidebar_prod.contains(".truncate("),
            "GPUI 0.2.2 forbids .truncate() in sidebar.rs"
        );
        Ok(())
    }

    #[test]
    fn sidebar_reorder_visual_feedback_uses_brass_insertion_rail_dashed_folder_and_ghost_card()
    -> Result<(), owo_mux_core::CoreError> {
        const {
            assert!(super::DROP_INDICATOR_HEIGHT_PX == 2.0);
            assert!(super::DROP_INDICATOR_OUTSET_PX == 3.0);
            assert!(super::DROP_INDICATOR_CAP_SIZE_PX == 6.0);
            assert!(super::DROP_TARGET_BORDER_PX == 1.5);
            assert!(super::DRAG_GHOST_BORDER_PX == 1.5);
            assert!(super::DROP_TARGET_BG_TINT_ALPHA >= 0.20);
            assert!(super::DROP_TARGET_BG_TINT_ALPHA <= 0.25);
            assert!(super::DRAGGED_SESSION_OPACITY == 0.40);
            assert!(super::FOLDER_DRAG_AUTO_EXPAND_DURATION.as_millis() == 400);
        }
        assert_eq!(super::GROUP_INTO_FOLDER_BADGE_LABEL, "Group into folder");
        assert_eq!(super::MOVE_INTO_FOLDER_BADGE_LABEL, "Move into folder");

        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let target_bg = super::drop_target_bg_color(colors);
        assert_eq!(
            target_bg,
            theme::blend_rgb(
                colors.bg_surface_active,
                colors.accent_primary,
                super::DROP_TARGET_BG_TINT_ALPHA,
            )
        );
        assert_ne!(
            target_bg, colors.bg_surface_active,
            "drop-target background must be visibly accent-tinted over bg_surface_active"
        );

        let halo = super::drop_insertion_bar_halo(colors.accent_primary);
        assert_eq!(halo.len(), 1);
        assert!(f32::from(halo[0].blur_radius) > 0.0);

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;
        assert!(
            sidebar_prod.contains("MOVE_INTO_FOLDER_BADGE_LABEL"),
            "Expanded folder header must render Move into folder badge on IntoFolder drop target"
        );
        assert!(
            sidebar_prod.contains("border(px(DROP_TARGET_BORDER_PX)).border_dashed()"),
            "Drop targets must use a 1.5 px dashed brass accent_primary border"
        );
        assert!(
            sidebar_prod.contains("render_drag_ghost_card"),
            "Active drags must render a floating 1.5 px brass-bordered ghost card"
        );
        Ok(())
    }

    #[test]
    fn drag_ghost_top_y_px_sits_strictly_below_cursor_and_clamps_non_negative() {
        let list_origin_y = 80.0;
        let cursor_y = 200.0;
        let cursor_local_y = cursor_y - list_origin_y;
        let top_y = super::drag_ghost_top_y_px(cursor_y, list_origin_y);
        assert!(
            top_y > cursor_local_y,
            "ghost card top ({top_y}) must sit strictly below cursor local Y ({cursor_local_y}) so drop targets stay visible"
        );
        assert_eq!(top_y, cursor_local_y + super::DRAG_GHOST_CURSOR_Y_OFFSET_PX);

        let at_top_edge = super::drag_ghost_top_y_px(list_origin_y, list_origin_y);
        assert!(at_top_edge > 0.0);
        assert_eq!(at_top_edge, super::DRAG_GHOST_CURSOR_Y_OFFSET_PX);

        let above_origin = super::drag_ghost_top_y_px(list_origin_y - 100.0, list_origin_y);
        assert_eq!(above_origin, 0.0);

        const {
            assert!(super::DRAG_GHOST_CURSOR_Y_OFFSET_PX > 0.0);
            assert!(super::DRAG_GHOST_LEFT_OFFSET_PX > 0.0);
            assert!(super::DRAG_GHOST_OPACITY > 0.0 && super::DRAG_GHOST_OPACITY < 0.95);
        }
    }

    #[test]
    fn helper_session_palette_and_launch_button_use_distinct_purple_identity() {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let base_idle = super::resolve_session_item_palette(
            false,
            false,
            SessionStatus::Running,
            false,
            colors,
        );
        let helper_idle = super::apply_helper_session_palette(
            base_idle,
            true,
            false,
            false,
            SessionStatus::Running,
            colors,
        );
        assert_eq!(
            helper_idle.border_rgba,
            Some(super::opaque_rgba(colors.helper_accent))
        );
        assert_ne!(helper_idle.bg_rgba, base_idle.bg_rgba);

        let non_helper = super::apply_helper_session_palette(
            base_idle,
            false,
            false,
            false,
            SessionStatus::Running,
            colors,
        );
        assert_eq!(non_helper, base_idle);

        let base_error =
            super::resolve_session_item_palette(true, false, SessionStatus::Error, false, colors);
        let helper_error = super::apply_helper_session_palette(
            base_error,
            true,
            true,
            false,
            SessionStatus::Error,
            colors,
        );
        assert_eq!(
            helper_error.border_rgba,
            Some(super::opaque_rgba(colors.status_error)),
            "error status border must stay highest priority on helper sessions"
        );

        assert_eq!(super::HELPER_BADGE_LABEL, "HELPER");
        assert_eq!(super::helper_session_glow_shadow(colors).len(), 1);
    }

    #[test]
    fn sidebar_hides_helper_sessions_and_places_plus_in_sessions_header()
    -> Result<(), owo_mux_core::CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let local_id = HostId::new("local");
        let s1 = controller.create_session(&local_id, "alpha".into(), None)?;
        let helper_root = controller.create_session(&local_id, "OwO Helper".into(), None)?;
        controller.set_session_helper(helper_root, true)?;
        let s2 = controller.create_session(&local_id, "beta".into(), None)?;
        let helper_in_folder =
            controller.create_session(&local_id, "OwO Helper Foldered".into(), None)?;
        controller.set_session_helper(helper_in_folder, true)?;

        let folder = controller.create_folder("Work")?;
        controller.set_session_folder(s2, Some(&folder.id))?;
        controller.set_session_folder(helper_in_folder, Some(&folder.id))?;

        assert_eq!(count_sidebar_sessions(controller.sessions()), 2);
        let (folder_count, _, _) = aggregate_folder_status(controller.sessions(), &folder.id);
        assert_eq!(folder_count, 1);

        let items = build_sidebar_display_items(&controller);
        let rendered_ids: Vec<SessionId> = items
            .iter()
            .filter_map(|item| match item {
                SidebarDisplayItem::SessionRow { session_id, .. } => Some(*session_id),
                SidebarDisplayItem::FolderHeader { .. } => None,
            })
            .collect();
        assert_eq!(rendered_ids, vec![s2, s1]);
        assert!(!rendered_ids.contains(&helper_root));
        assert!(!rendered_ids.contains(&helper_in_folder));

        let sidebar_src = include_str!("sidebar.rs");
        let sidebar_prod = sidebar_src
            .split("#[cfg(test)]")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing prod section"))?;
        assert!(!sidebar_prod.contains("host_launch_bar"));
        assert!(!sidebar_prod.contains("sidebar-host-carousel"));
        let sessions_header_idx = sidebar_prod
            .find("\"sidebar-sessions-sub-bar\"")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing sidebar-sessions-sub-bar")
            })?;
        let plus_idx = sidebar_prod[sessions_header_idx..]
            .find("\"new-session-button\"")
            .map(|offset| sessions_header_idx + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing new-session-button in header")
            })?;
        assert!(
            !sidebar_prod.contains("\"sidebar-session-tracker-button\""),
            "Col 1 Sessions sub-bar must not render the retired Manage button (open via ⌘K / ⌘⇧S)"
        );
        let plus_block = &sidebar_prod[plus_idx..(plus_idx + 1200).min(sidebar_prod.len())];
        let count_block = &sidebar_prod[sessions_header_idx..plus_idx];
        assert!(
            plus_block.contains(".w(px(SESSIONS_HEADER_BUTTON_HEIGHT_PX))")
                && plus_block.contains(".h(px(SESSIONS_HEADER_BUTTON_HEIGHT_PX))"),
            "+ header button must be 24x24px using SESSIONS_HEADER_BUTTON_HEIGHT_PX"
        );
        assert!(
            plus_block.contains(".bg(rgba(theme::accent_soft_rgba(colors)))")
                && plus_block.contains(".border_color(rgba(theme::accent_card_border_rgba(colors)))")
                && plus_block.contains(".text_color(rgb(colors.accent_primary))"),
            "+ button must use recessed --accent-soft fill, --accent-border 1px border, and brass + glyph"
        );
        assert!(
            count_block.contains("format!(\"{visible_session_count}\")")
                && count_block.contains(".font_family(DEFAULT_TERMINAL_FONT_FAMILY)")
                && !count_block.contains("format!(\"({visible_session_count})\")"),
            "Sessions sub-bar count must render in muted monospace without parentheses"
        );
        let brand_card_idx = sidebar_prod
            .find("\"sidebar-brand-card\"")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar-brand-card"))?;
        let brand_card_block = &sidebar_prod[brand_card_idx..sessions_header_idx];
        assert!(
            !brand_card_block.contains("stoplight") && !brand_card_block.contains("traffic"),
            "Row 1 Col 1 Brand Card must never render duplicate macOS stoplights"
        );
        Ok(())
    }

    #[test]
    fn session_close_hold_fills_entire_tile_left_to_right() -> Result<(), owo_mux_core::CoreError> {
        assert!((super::normalize_session_close_hold_fill(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((super::normalize_session_close_hold_fill(0.5) - 0.0).abs() < f32::EPSILON);
        assert!((super::normalize_session_close_hold_fill(0.75) - 0.5).abs() < f32::EPSILON);
        assert!((super::normalize_session_close_hold_fill(1.0) - 1.0).abs() < f32::EPSILON);
        assert!((super::normalize_session_close_hold_fill(1.5) - 1.0).abs() < f32::EPSILON);

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        let row_fn_idx = sidebar_prod
            .find("let build_expanded_session_row =")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing build_expanded_session_row")
            })?;
        let row_fn_end = sidebar_prod[row_fn_idx..]
            .find("for group in group_sidebar_display_items")
            .map(|offset| row_fn_idx + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend(
                    "test",
                    "missing end of build_expanded_session_row",
                )
            })?;
        let row_fn = &sidebar_prod[row_fn_idx..row_fn_end];

        let row_start_idx = row_fn.find("\"sidebar-session-{}\"").ok_or_else(|| {
            owo_mux_core::CoreError::backend("test", "missing sidebar-session row")
        })?;
        let span_recorder_idx = row_fn[row_start_idx..]
            .find("render_item_span_recorder")
            .map(|offset| row_start_idx + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_item_span_recorder")
            })?;
        let row_header = &row_fn[row_start_idx..span_recorder_idx];
        assert!(
            row_header.contains(".h(px(SIDEBAR_SESSION_ROW_HEIGHT_PX))")
                && row_header.contains(".overflow_hidden()"),
            "session row must enforce fixed SIDEBAR_SESSION_ROW_HEIGHT_PX and .overflow_hidden() while drop insertion bars mount on the outer unclipped wrapper"
        );
        let wrapper_idx = row_fn
            .find("if show_drop_before || show_drop_after")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend(
                    "test",
                    "missing unclipped drop-insertion wrapper around session row",
                )
            })?;
        let wrapper_section = &row_fn[wrapper_idx..];
        assert!(
            !wrapper_section.contains(".overflow_hidden()")
                && wrapper_section.contains("render_drop_insertion_bar(DropBarEdge::Top")
                && wrapper_section.contains("render_drop_insertion_bar(DropBarEdge::Bottom"),
            "drop insertion bars must mount on an unclipped wrapper outside the overflow_hidden session row"
        );

        let close_btn_idx = row_fn.find("\"close-session-{}\"").ok_or_else(|| {
            owo_mux_core::CoreError::backend("test", "missing close-session button")
        })?;
        let before_close_btn = &row_fn[span_recorder_idx..close_btn_idx];
        let close_btn_section = &row_fn[close_btn_idx..];

        assert!(
            before_close_btn.contains(".inset_0()")
                && before_close_btn.contains(".overflow_hidden()")
                && before_close_btn.contains(".w(relative("),
            "build_expanded_session_row must mount a left-to-right .w(relative(...)) fill inside an .inset_0().overflow_hidden() clip layer on the session row"
        );
        assert!(
            !close_btn_section.contains(".h(relative(progress))"),
            "close-session-{{}} must not render the old bottom-to-top .h(relative(progress)) fill"
        );
        Ok(())
    }

    #[test]
    fn sidebar_renders_borderless_buddies_status_cutout_radial_hold_and_tree_rail()
    -> Result<(), owo_mux_core::CoreError> {
        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        assert!(
            !sidebar_prod.contains("session_corner_micro_badge")
                && !sidebar_prod.contains("render_session_corner_micro_badge"),
            "Borderless Buddy sidebar must not render corner kind pips"
        );
        assert!(
            !sidebar_prod.contains("\"Surfaces\""),
            "Unified Sessions tree must not render a separate Surfaces section"
        );

        let dot_fn_idx = sidebar_prod
            .find("fn render_buddy_status_dot(")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_buddy_status_dot")
            })?;
        let dot_fn = &sidebar_prod[dot_fn_idx..(dot_fn_idx + 600).min(sidebar_prod.len())];
        assert!(
            dot_fn.contains("SIDEBAR_BUDDY_STATUS_DOT_PX") && dot_fn.contains(".border_2()"),
            "9x9px status dot must use a 2px panel-colored cutout"
        );
        assert!(
            sidebar_prod.contains("render_close_hold_radial_ring("),
            "600ms Hold-to-Close must render a centered crimson radial progress ring"
        );
        assert!(
            sidebar_prod.contains("TREE_RAIL_MARGIN_LEFT_PX")
                && sidebar_prod.contains("TREE_RAIL_PADDING_LEFT_PX")
                && sidebar_prod.contains("FOLDER_HEADER_FONT_PX")
                && sidebar_prod.contains("FOLDER_COUNT_FONT_PX"),
            "Collapsible folders must use 11.5px headers, 10px monospace counts, and aligned 1px tree rails"
        );
        Ok(())
    }

    #[test]
    fn drag_collapsed_folder_auto_expand_triggers_after_400ms_and_cancels_on_leave()
    -> Result<(), owo_mux_core::CoreError> {
        use std::time::{Duration, Instant};

        let spans = vec![
            SidebarItemSpan {
                kind: SidebarSpanKind::FolderHeader {
                    folder_id: "folder-a".into(),
                },
                top_y_px: 100.0,
                bottom_y_px: 130.0,
            },
            SidebarItemSpan {
                kind: SidebarSpanKind::SessionRow {
                    session_id: SessionId::new(1),
                    session_index: 0,
                    folder_id: None,
                },
                top_y_px: 134.0,
                bottom_y_px: 174.0,
            },
        ];
        let mut drag = SessionDragReorderState::begin(SessionId::new(1), 0, 154.0)
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "begin drag failed"))?;
        let t0 = Instant::now();
        assert!(drag.update_pointer(115.0, &spans, 1));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::IntoFolder("folder-a".into()))
        );

        let armed = drag.sync_collapsed_folder_hover(|id| id == "folder-a", t0);
        let Some((armed_id, gen1)) = armed else {
            return Err(owo_mux_core::CoreError::backend(
                "test",
                "expected collapsed folder hover to arm timer",
            ));
        };
        assert_eq!(armed_id, "folder-a");
        assert_eq!(
            drag.sync_collapsed_folder_hover(|id| id == "folder-a", t0 + Duration::from_millis(100)),
            None
        );
        assert_eq!(
            drag.take_ready_auto_expand_folder(
                gen1,
                |id| id == "folder-a",
                t0 + Duration::from_millis(399),
            ),
            None
        );
        assert_eq!(
            drag.take_ready_auto_expand_folder(
                gen1,
                |id| id == "folder-a",
                t0 + Duration::from_millis(400),
            ),
            Some("folder-a".into())
        );

        let armed2 = drag.sync_collapsed_folder_hover(|id| id == "folder-a", t0);
        let Some((_, gen2)) = armed2 else {
            return Err(owo_mux_core::CoreError::backend(
                "test",
                "expected re-arm after consumption",
            ));
        };
        drag.drop_target = None;
        assert_eq!(drag.sync_collapsed_folder_hover(|id| id == "folder-a", t0), None);
        assert_eq!(
            drag.take_ready_auto_expand_folder(
                gen2,
                |id| id == "folder-a",
                t0 + Duration::from_millis(500),
            ),
            None
        );
        Ok(())
    }

    #[test]
    fn recording_indicator_opacity_pulses_with_smooth_breathing_intensity() {
        let trough = super::recording_indicator_opacity(0);
        let peak = super::recording_indicator_opacity(crate::theme::CMD_B_BREATH_PERIOD_MS / 2);
        assert!((trough - 0.35).abs() < 1e-5, "trough opacity was {trough}");
        assert!((peak - 1.0).abs() < 1e-5, "peak opacity was {peak}");
        for now_ms in (0..=crate::theme::CMD_B_BREATH_PERIOD_MS).step_by(50) {
            let opacity = super::recording_indicator_opacity(now_ms);
            assert!(
                (0.35..=1.0).contains(&opacity) && opacity.is_finite(),
                "recording opacity out of range at {now_ms}ms: {opacity}"
            );
        }
    }

    #[test]
    fn recording_indicator_dot_anchors_top_left_in_expanded_and_condensed_without_collisions()
    -> Result<(), owo_mux_core::CoreError> {
        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        let dot_fn_idx = sidebar_prod
            .find("fn render_recording_indicator_dot(")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_recording_indicator_dot")
            })?;
        let dot_fn = &sidebar_prod[dot_fn_idx..(dot_fn_idx + 500).min(sidebar_prod.len())];
        assert!(
            dot_fn.contains(".top(px(")
                && dot_fn.contains(".left(px(")
                && dot_fn.contains("colors.status_error")
                && dot_fn.contains("recording_indicator_opacity"),
            "recording indicator dot must anchor top-left, use colors.status_error, and pulse via recording_indicator_opacity"
        );
        assert!(
            sidebar_prod.matches("render_recording_indicator_dot(").count() >= 3,
            "recording indicator dot must be defined and rendered in expanded (buddy + ring) mode"
        );
        Ok(())
    }

    #[test]
    fn share_mode_badge_color_maps_watch_amber_and_drive_red() {
        let colors = ThemeColors::default();
        assert_eq!(
            super::share_mode_badge_color(&owo_mux_core::SessionShareMode::None, colors),
            None
        );
        assert_eq!(
            super::share_mode_badge_color(
                &owo_mux_core::SessionShareMode::Watch {
                    peer_label: Some("alice".into()),
                },
                colors,
            ),
            Some(colors.context_warn)
        );
        assert_eq!(
            super::share_mode_badge_color(
                &owo_mux_core::SessionShareMode::Drive { peer_label: None },
                colors,
            ),
            Some(colors.status_error)
        );
    }

    #[test]
    fn sidebar_expanded_only_tree_rail_padding_and_manage_brass_parity()
    -> Result<(), owo_mux_core::CoreError> {
        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        assert!(
            !sidebar_prod.contains("sidebar-condensed-panel")
                && !sidebar_prod.contains("render_sidebar_edge_toggle_rail"),
            "Condensed sidebar mode and right-edge toggle rail must be removed"
        );

        let tree_rail_idx = sidebar_prod
            .find(".ml(px(TREE_RAIL_MARGIN_LEFT_PX))")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing tree rail block"))?;
        let tree_rail_block = &sidebar_prod[tree_rail_idx.saturating_sub(200)..tree_rail_idx + 120];
        assert!(
            !tree_rail_block.contains(".w_full()"),
            "Folder children container must omit .w_full() alongside .ml(px(TREE_RAIL_MARGIN_LEFT_PX)) to prevent right-edge clipping"
        );

        assert!(
            !sidebar_prod.contains("\"sidebar-session-tracker-button\""),
            "Col 1 Sessions sub-bar must not render the retired Manage button"
        );
        Ok(())
    }

    #[test]
    fn sidebar_session_tabs_enforce_uniform_fixed_height_invariants()
    -> Result<(), owo_mux_core::CoreError> {
        let row_height = theme::SIDEBAR_SESSION_ROW_HEIGHT_PX;
        assert_eq!(row_height, 48.0);
        // Inner height after 1 px top/bottom border (2 px) + py_1 vertical padding (8 px).
        let inner_height = row_height - 2.0 - 8.0;
        let title_and_subtitle_height =
            super::SIDEBAR_TITLE_LINE_HEIGHT_PX + theme::SIDEBAR_META_LINE_HEIGHT_PX;
        // Inline rename input adds py_0p5 (4 px) + border_1 (2 px) around the 17 px title line.
        let rename_and_subtitle_height =
            (super::SIDEBAR_TITLE_LINE_HEIGHT_PX + 4.0 + 2.0) + theme::SIDEBAR_META_LINE_HEIGHT_PX;

        assert!(
            super::SIDEBAR_BUDDY_BUTTON_SIZE_PX <= inner_height,
            "avatar/monogram ({}) must fit inside inner row height ({inner_height})",
            super::SIDEBAR_BUDDY_BUTTON_SIZE_PX
        );
        assert!(
            super::CLOSE_HOLD_RING_SIZE_PX <= inner_height,
            "close button ({}) must fit inside inner row height ({inner_height})",
            super::CLOSE_HOLD_RING_SIZE_PX
        );
        assert!(
            title_and_subtitle_height <= inner_height,
            "title + subtitle ({title_and_subtitle_height}) must fit inside inner row height ({inner_height})"
        );
        assert!(
            rename_and_subtitle_height <= inner_height,
            "inline rename + subtitle ({rename_and_subtitle_height}) must fit inside inner row height ({inner_height})"
        );

        let sidebar_prod = include_str!("sidebar.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing sidebar source"))?;

        let menu_card_start = sidebar_prod
            .find("fn render_expanded_sidebar_menu_card(")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing render_expanded_sidebar_menu_card")
            })?;
        let menu_card_end = sidebar_prod[menu_card_start..]
            .find("fn render_expanded_ecosystem_status_strip(")
            .map(|offset| menu_card_start + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend(
                    "test",
                    "missing render_expanded_ecosystem_status_strip",
                )
            })?;
        let menu_card_fn = &sidebar_prod[menu_card_start..menu_card_end];
        assert!(
            menu_card_fn.contains(".h(px(SIDEBAR_SESSION_ROW_HEIGHT_PX))")
                && menu_card_fn.contains(".flex_shrink_0()")
                && menu_card_fn.contains(".overflow_hidden()"),
            "open center/artifact/app sidebar cards must share fixed SIDEBAR_SESSION_ROW_HEIGHT_PX + flex_shrink_0 + overflow_hidden"
        );

        let title_col_start = sidebar_prod
            .find("let title_column = div()")
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing title_column definition")
            })?;
        let title_col_end = sidebar_prod[title_col_start..]
            .find("let is_dragged_item")
            .map(|offset| title_col_start + offset)
            .ok_or_else(|| {
                owo_mux_core::CoreError::backend("test", "missing is_dragged_item marker")
            })?;
        let title_col_block = &sidebar_prod[title_col_start..title_col_end];
        assert!(
            !title_col_block.contains("render_sidebar_share_badge"),
            "share badge must render inline on the subtitle row instead of stacking a 3rd vertical child in title_column"
        );
        Ok(())
    }
}
