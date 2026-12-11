use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    FocusHandle, Focusable, MouseButton, Pixels, Point, Render, ScrollDelta, ScrollWheelEvent,
    Size, Subscription, Task, UTF16Selection, WeakEntity, Window, canvas, div, point, prelude::*,
    px, rgb, size,
};
use owo_mux_core::{
    CockpitController, SessionId, SmartCopyTarget, TerminalBackend, TerminalLinkSpan,
    TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent, TerminalScroll,
    TerminalScrollback, TerminalSelection, TerminalSize, TerminalSnapshot, ThemeColors,
    clamp_mouse_scroll_multiplier, clamp_terminal_padding_px, file_url_to_html_path,
    is_safe_openable_url, normalize_html_artifact_path,
};

use crate::cockpit_shell::{
    AMBIENT_TERMINAL_TOP_INSET_PX, CURSOR_BLINK_HALF_PERIOD_MS, CockpitShell,
    INITIAL_CELL_WIDTH_PX, MAX_MOUSE_WHEEL_STEPS_PER_EVENT, PanelDirtyMask,
    TERMINAL_LINK_PREVIEW_MAX_WIDTH_PX, should_blink_terminal_cursor, to_key_modifiers,
};
use crate::macos_window::{self, TerminalDropTarget};
use crate::mouse_coalesce::MouseReportCoalescer;
use crate::terminal_canvas::{
    ShapedRowCache, SmoothScrollFrame, TerminalContextMenuState, TerminalRenderConfig,
    TerminalSelectionState, clamp_menu_origin, compute_terminal_size_from_pixels_with_padding,
    estimate_terminal_context_menu_height, paint_terminal_snapshot, wheel_scroll_lines,
};
use crate::theme::TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX;

/// Minimum interval between consecutive selection-drag autoscroll steps (~66 Hz across 60/120 Hz displays).
pub(crate) const DRAG_AUTOSCROLL_INTERVAL: Duration = Duration::from_millis(15);

/// Identifies which terminal surface an `Entity<TerminalPane>` hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TerminalPaneRole {
    /// Primary center-stage interactive terminal pane tracking `controller.active_session_id()`.
    Center,
    /// Docked always-on `OwO Helper` terminal pane inside the Right Drawer tracking `controller.helper_session_id()`.
    Helper,
}

impl TerminalPaneRole {
    /// Returns the stable GPUI element id for this pane's interactive terminal surface.
    pub(crate) const fn surface_element_id(self) -> &'static str {
        match self {
            Self::Center => "terminal-surface-wrapper",
            Self::Helper => "right-drawer-helper-terminal",
        }
    }

    /// Maps this pane role to its corresponding native macOS AppKit `TerminalDropTarget`.
    pub(crate) const fn drop_target(self) -> TerminalDropTarget {
        match self {
            Self::Center => TerminalDropTarget::CenterTerminal,
            Self::Helper => TerminalDropTarget::HelperTerminal,
        }
    }

    /// Returns the `PanelDirtyMask` bit covering the cached parent view hosting this pane.
    pub(crate) const fn dirty_mask(self) -> PanelDirtyMask {
        match self {
            Self::Center => PanelDirtyMask::TERMINAL,
            Self::Helper => PanelDirtyMask::RIGHT_DRAWER,
        }
    }

    /// Returns the `PanelDirtyMask` to repaint after a scroll or selection-drag tick on this pane.
    pub(crate) const fn scroll_dirty_mask(self, dismissed_context_menu: bool) -> PanelDirtyMask {
        if dismissed_context_menu {
            self.dirty_mask().union(PanelDirtyMask::SHELL_CHROME)
        } else {
            self.dirty_mask()
        }
    }

    /// Resolves the `SessionId` currently bound to this pane role in `controller`.
    pub(crate) fn session_id(self, controller: &CockpitController) -> Option<SessionId> {
        match self {
            Self::Center => controller.active_session_id(),
            Self::Helper => controller.helper_session_id(),
        }
    }
}

/// Edge row read for `(session_id, above, viewport position)`; `None` inside when no row exists past that edge.
pub(crate) type CachedEdgeRow = (
    (SessionId, bool, TerminalScrollback),
    Option<Arc<TerminalSnapshot>>,
);

/// Self-invalidating viewport anchor for `PaneScrollState`; any session, grid, font, or non-wheel viewport change clears sub-row offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollAnchor {
    pub(crate) session_id: SessionId,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) line_height_bits: u32,
    pub(crate) viewport_top: u64,
    pub(crate) at_bottom: bool,
}

/// Prepaint's smooth-scroll result: the pixel offset, the edge row it reveals, and the selection projected onto it.
pub(crate) struct PreparedSmoothScroll {
    /// Remainder painted as the grid's pixel offset (see `SmoothScrollFrame::offset_px`).
    pub(crate) offset_px: f32,
    /// One-row snapshot of the row just past the viewport edge.
    pub(crate) edge_row: Arc<TerminalSnapshot>,
    /// The active selection projected onto `edge_row`.
    pub(crate) edge_selection: Option<TerminalSelection>,
}

/// `true` when the viewport moved between frames without a wheel event, unless it only followed output at the
/// live bottom; `previous` is `None` right after a wheel event. Anchors are `(viewport_top, at_live_bottom)`.
pub(crate) fn viewport_moved_without_wheel(
    previous: Option<(u64, bool)>,
    current: (u64, bool),
) -> bool {
    previous.is_some_and(|(top, at_bottom)| top != current.0 && !(at_bottom && current.1))
}

/// Self-invalidating per-pane trackpad smooth-scroll remainder, precision flag, session-keyed edge-row cache, and anchor.
#[derive(Debug, Default)]
pub(crate) struct PaneScrollState {
    /// Sub-line vertical scroll remainder carried across high-resolution macOS trackpad wheel events.
    pub(crate) pixel_remainder: f32,
    /// `true` while `pixel_remainder` may paint as a pixel offset: trackpad (pixel) deltas outside mouse reporting.
    pub(crate) remainder_is_precise: bool,
    /// Row past the viewport edge revealed by the painted offset, keyed by `(session_id, above, viewport_position)`.
    /// A row below can sit in the active area, so a snapshot refetch drops it; rows above are settled scrollback.
    pub(crate) smooth_scroll_edge: Option<CachedEdgeRow>,
    /// Session, grid geometry, line height, and viewport position the remainder was last painted against.
    pub(crate) anchor: Option<ScrollAnchor>,
    /// `true` right after a wheel event so the next prepaint accepts the new `viewport_top` without invalidating.
    wheel_updated_viewport: bool,
    /// Session that received the most recent wheel event, guarding against session switches before prepaint.
    wheel_session_id: Option<SessionId>,
}

/// Compatibility alias for `PaneScrollState` used in unit tests.
#[cfg(test)]
pub(crate) type TerminalScrollController = PaneScrollState;

impl PaneScrollState {
    /// Resets all smooth-scroll state to whole-row alignment (e.g. on session switch or respawn).
    pub(crate) fn reset(&mut self) {
        self.pixel_remainder = 0.0;
        self.remainder_is_precise = false;
        self.smooth_scroll_edge = None;
        self.anchor = None;
        self.wheel_updated_viewport = false;
        self.wheel_session_id = None;
    }

    /// Drops any cached below-viewport edge row on snapshot refresh while preserving settled scrollback rows above.
    pub(crate) fn prune_below_edge_cache(&mut self) {
        self.smooth_scroll_edge = self
            .smooth_scroll_edge
            .take()
            .filter(|((_, above, _), _)| *above);
    }

    /// Records the remainder and precision from a scroll-wheel event and marks the next prepaint as wheel-driven.
    pub(crate) fn record_wheel(&mut self, remainder: f32, is_precise: bool) {
        self.pixel_remainder = remainder;
        self.remainder_is_precise = is_precise;
        self.wheel_updated_viewport = true;
    }

    /// Records a scroll-wheel event scoped to `session_id` so a session switch before prepaint self-invalidates.
    pub(crate) fn record_wheel_for_session(
        &mut self,
        session_id: SessionId,
        remainder: f32,
        is_precise: bool,
    ) {
        if self.wheel_session_id.is_some_and(|prev| prev != session_id) {
            self.smooth_scroll_edge = None;
            self.anchor = None;
        }
        self.wheel_session_id = Some(session_id);
        self.record_wheel(remainder, is_precise);
    }

    /// Resolves the trackpad scroll remainder into the pixel offset and revealed edge row to paint.
    /// Self-invalidates on session, grid size, line height, or non-wheel viewport jumps.
    pub(crate) fn resolve_smooth_scroll_frame<FBottom, FEdge>(
        &mut self,
        session_id: Option<SessionId>,
        snapshot: Option<&TerminalSnapshot>,
        line_height_px: f32,
        selection: &TerminalSelectionState,
        is_viewport_at_bottom: FBottom,
        read_edge_row: FEdge,
    ) -> Option<PreparedSmoothScroll>
    where
        FBottom: FnOnce(SessionId) -> Option<bool>,
        FEdge: FnOnce(SessionId, bool, &TerminalSnapshot) -> Option<Arc<TerminalSnapshot>>,
    {
        let offset_px = self.pixel_remainder;
        if !self.remainder_is_precise || offset_px == 0.0 || !offset_px.is_finite() {
            return None;
        }
        let (session_id, snapshot) = (session_id?, snapshot?);
        if self.wheel_session_id.is_some_and(|sid| sid != session_id) {
            self.reset();
            return None;
        }
        let at_bottom = is_viewport_at_bottom(session_id)?;
        let current = ScrollAnchor {
            session_id,
            cols: snapshot.cols,
            rows: snapshot.rows,
            line_height_bits: line_height_px.to_bits(),
            viewport_top: snapshot.scrollback.viewport_top,
            at_bottom,
        };
        let wheel_driven = std::mem::take(&mut self.wheel_updated_viewport);
        if let Some(prev) = self.anchor {
            let geometry_or_session_changed = prev.session_id != current.session_id
                || prev.cols != current.cols
                || prev.rows != current.rows
                || prev.line_height_bits != current.line_height_bits;
            if geometry_or_session_changed {
                self.reset();
                self.anchor = Some(current);
                return None;
            }
            if !wheel_driven
                && viewport_moved_without_wheel(
                    Some((prev.viewport_top, prev.at_bottom)),
                    (current.viewport_top, current.at_bottom),
                )
            {
                self.pixel_remainder = 0.0;
                self.anchor = Some(current);
                return None;
            }
        }
        self.anchor = Some(current);
        let key = (session_id, offset_px > 0.0, snapshot.scrollback);
        let edge_row = match &self.smooth_scroll_edge {
            Some((cached_key, row)) if *cached_key == key => row.clone(),
            _ => {
                let row = read_edge_row(session_id, key.1, snapshot);
                self.smooth_scroll_edge = Some((key, row.clone()));
                row
            }
        }?;
        let edge_selection = selection.selection_for(Some(session_id), &edge_row);
        Some(PreparedSmoothScroll {
            offset_px,
            edge_row,
            edge_selection,
        })
    }
}

/// Selection-drag autoscroll state carried across display-link frames.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DragAutoscroll {
    /// Latest window-coordinate pointer position of the drag, held still between mouse moves.
    pub(crate) pointer: Point<Pixels>,
    /// When the last autoscroll step ran, `None` before the first.
    pub(crate) last_scroll: Option<Instant>,
}

/// What one display-link frame of selection-drag autoscroll does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragAutoscrollTick {
    /// The pointer left the edge zone or the drag ended: disarm the loop.
    Stop,
    /// Inside the edge zone, but the last step was under `DRAG_AUTOSCROLL_INTERVAL` ago.
    Wait,
    /// Scroll `lines` and repaint the `dirty` panels.
    Scroll { lines: isize, dirty: PanelDirtyMask },
}

/// Decides one autoscroll frame from the edge-zone `lines` and the time `since_last` step, so the cadence holds at 60 and 120 Hz.
pub(crate) fn drag_autoscroll_tick(
    role: TerminalPaneRole,
    lines: isize,
    since_last: Option<Duration>,
) -> DragAutoscrollTick {
    if lines == 0 {
        DragAutoscrollTick::Stop
    } else if since_last.is_some_and(|elapsed| elapsed < DRAG_AUTOSCROLL_INTERVAL) {
        DragAutoscrollTick::Wait
    } else {
        DragAutoscrollTick::Scroll {
            lines,
            dirty: role.scroll_dirty_mask(false),
        }
    }
}

/// Lightweight read-only props queried from `CockpitShell` while rendering a `TerminalPane`.
pub(crate) struct TerminalPaneRenderProps {
    pub(crate) colors: ThemeColors,
    pub(crate) render_config: TerminalRenderConfig,
    pub(crate) effective_terminal_bg: u32,
    pub(crate) mouse_hidden_while_typing: bool,
    pub(crate) ambient_top_inset: bool,
    pub(crate) native_drag_hover: bool,
    pub(crate) has_open_overlay: bool,
    pub(crate) share_mode: owo_mux_core::SessionShareMode,
}

/// Returns the active pane border and badge accent color for `share_mode` (amber for `Watch`, red for `Drive`).
pub(crate) const fn terminal_share_accent_color(
    share_mode: &owo_mux_core::SessionShareMode,
    colors: ThemeColors,
) -> Option<u32> {
    match share_mode {
        owo_mux_core::SessionShareMode::None => None,
        owo_mux_core::SessionShareMode::Watch { .. } => Some(colors.context_warn),
        owo_mux_core::SessionShareMode::Drive { .. } => Some(colors.status_error),
    }
}

/// Output produced by `CockpitShell::prepaint_terminal_pane` and consumed by `TerminalPane`'s canvas paint closure.
pub(crate) struct TerminalPanePrepaint {
    pub(crate) cell_width: Pixels,
    pub(crate) session_id: Option<SessionId>,
    pub(crate) snapshot: Option<Arc<TerminalSnapshot>>,
    pub(crate) selection: Option<TerminalSelection>,
    pub(crate) smooth_scroll: Option<PreparedSmoothScroll>,
}

/// Unified GPUI terminal pane entity shared by both Center Stage and Docked `OwO Helper`.
///
/// Owns all per-pane UI state — native GPUI `FocusHandle`, smooth scroll controller,
/// selection and context-menu state, shaped-row glyph cache, cached snapshot/dirty flags,
/// cursor blink state, Cmd-hovered link state, drag autoscroll, and coalesced mouse reporting.
pub(crate) struct TerminalPane {
    role: TerminalPaneRole,
    shell: WeakEntity<CockpitShell>,
    focus_handle: FocusHandle,
    is_focused: bool,
    pub(crate) scroll: PaneScrollState,
    pub(crate) selection: TerminalSelectionState,
    pub(crate) shaped_row_cache: Rc<RefCell<ShapedRowCache>>,
    pub(crate) cached_snapshot: Option<Arc<TerminalSnapshot>>,
    pub(crate) snapshot_dirty: bool,
    pub(crate) last_viewport_size: Option<TerminalSize>,
    pub(crate) cursor_blink_visible: bool,
    pub(crate) cursor_blink_next_toggle_ms: Option<u64>,
    pub(crate) hovered_link: Option<TerminalLinkSpan>,
    pub(crate) last_pointer_position: Option<Point<Pixels>>,
    pub(crate) drag_autoscroll: Option<DragAutoscroll>,
    pub(crate) mouse_reports: MouseReportCoalescer,
    pub(crate) mouse_flush_task: Option<Task<()>>,
    /// Active macOS IME composition text (`setMarkedText`), painted inline underlined at the cursor cell.
    pub(crate) ime_marked_text: Option<String>,
    /// Selected UTF-16 range inside `ime_marked_text` reported back to AppKit `NSTextInputClient`.
    pub(crate) ime_selected_range_utf16: Option<Range<usize>>,
    /// Window-coordinate bounds of the active cursor cell for anchoring IME candidate / press-and-hold popovers.
    pub(crate) last_cursor_cell_bounds: Option<Bounds<Pixels>>,
    _focus_subscription: Subscription,
    _blur_subscription: Subscription,
}

impl TerminalPane {
    /// Constructs a new `TerminalPane` for `role` with its own native GPUI `FocusHandle` and focus/blur observers.
    pub(crate) fn new(
        role: TerminalPaneRole,
        shell: WeakEntity<CockpitShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let shell_for_focus = shell.clone();
        let focus_subscription = cx.on_focus(&focus_handle, window, move |pane, _window, cx| {
            pane.is_focused = true;
            pane.cursor_blink_visible = true;
            cx.notify();
            let shell_weak = shell_for_focus.clone();
            cx.defer(move |cx| {
                if let Some(shell_entity) = shell_weak.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.on_terminal_pane_focus_changed(role, true, shell_cx);
                    });
                }
            });
        });
        let shell_for_blur = shell.clone();
        let blur_subscription = cx.on_blur(&focus_handle, window, move |pane, _window, cx| {
            pane.is_focused = false;
            pane.cursor_blink_next_toggle_ms = None;
            pane.cursor_blink_visible = true;
            pane.hovered_link = None;
            pane.ime_marked_text = None;
            pane.ime_selected_range_utf16 = None;
            cx.notify();
            let shell_weak = shell_for_blur.clone();
            cx.defer(move |cx| {
                if let Some(shell_entity) = shell_weak.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.on_terminal_pane_focus_changed(role, false, shell_cx);
                    });
                }
            });
        });
        Self {
            role,
            shell,
            focus_handle,
            is_focused: false,
            scroll: PaneScrollState::default(),
            selection: TerminalSelectionState::new(INITIAL_CELL_WIDTH_PX as f32),
            shaped_row_cache: Rc::new(RefCell::new(ShapedRowCache::new())),
            cached_snapshot: None,
            snapshot_dirty: true,
            last_viewport_size: None,
            cursor_blink_visible: true,
            cursor_blink_next_toggle_ms: None,
            hovered_link: None,
            last_pointer_position: None,
            drag_autoscroll: None,
            mouse_reports: MouseReportCoalescer::default(),
            mouse_flush_task: None,
            ime_marked_text: None,
            ime_selected_range_utf16: None,
            last_cursor_cell_bounds: None,
            _focus_subscription: focus_subscription,
            _blur_subscription: blur_subscription,
        }
    }

    /// Returns a clone of this pane's native GPUI `FocusHandle`.
    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Returns `true` when this pane's `FocusHandle` currently holds keyboard focus according to GPUI `on_focus`/`on_blur`.
    pub(crate) const fn is_focused(&self) -> bool {
        self.is_focused
    }

    /// Returns `true` only when cursor blinking should actively arm the shell's deadline timer (0 Hz idle otherwise).
    pub(crate) fn should_blink_cursor(
        &self,
        window_is_active: bool,
        cursor_blink_enabled: Option<bool>,
    ) -> bool {
        should_blink_terminal_cursor(
            window_is_active,
            self.is_focused,
            self.cached_snapshot.as_ref().map(|snap| snap.cursor),
            cursor_blink_enabled,
        )
    }

    /// Resets the cursor to solid-visible and re-arms the next half-period blink deadline only when blinking is active.
    pub(crate) fn reset_cursor_blink_solid(
        &mut self,
        now_ms: u64,
        window_is_active: bool,
        cursor_blink_enabled: Option<bool>,
    ) -> bool {
        let became_visible = !self.cursor_blink_visible;
        self.cursor_blink_visible = true;
        self.cursor_blink_next_toggle_ms =
            if self.should_blink_cursor(window_is_active, cursor_blink_enabled) {
                Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS))
            } else {
                None
            };
        became_visible
    }

    /// Clears cursor blink timers and restores solid cursor visibility (e.g. when the window deactivates).
    pub(crate) fn clear_cursor_blink(&mut self) {
        self.cursor_blink_next_toggle_ms = None;
        self.cursor_blink_visible = true;
    }

    /// Marks the cached snapshot stale and drops it so the next prepaint/read fetches a fresh snapshot.
    pub(crate) fn invalidate_snapshot(&mut self) {
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
    }

    /// Clears any in-flight macOS IME / dead-key composition state.
    pub(crate) fn clear_ime_marked_text(&mut self) {
        self.ime_marked_text = None;
        self.ime_selected_range_utf16 = None;
    }

    /// Resets snapshot, viewport size, scroll remainder, and selection when rebinding or respawning a session.
    pub(crate) fn reset_for_session_change(&mut self) {
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        self.last_viewport_size = None;
        self.scroll.reset();
        self.hovered_link = None;
        self.drag_autoscroll = None;
        self.clear_ime_marked_text();
    }

    /// Returns `true` while an active macOS IME / dead-key / press-and-hold composition owns keystrokes.
    pub(crate) fn has_ime_marked_text(&self) -> bool {
        self.ime_marked_text
            .as_deref()
            .is_some_and(|text| !text.is_empty())
    }
}

/// Converts a UTF-16 code-unit offset inside `text` to the nearest valid UTF-8 byte offset.
fn utf16_offset_to_utf8(text: &str, offset_utf16: usize) -> usize {
    let mut utf16_seen = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if utf16_seen >= offset_utf16 {
            return byte_idx;
        }
        utf16_seen += ch.len_utf16();
    }
    text.len()
}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let marked = self.ime_marked_text.as_deref()?;
        let len_utf16 = marked.encode_utf16().count();
        let clamped_start = range.start.min(len_utf16);
        let clamped_end = range.end.min(len_utf16).max(clamped_start);
        *adjusted_range = Some(clamped_start..clamped_end);
        let start_byte = utf16_offset_to_utf8(marked, clamped_start);
        let end_byte = utf16_offset_to_utf8(marked, clamped_end);
        Some(marked[start_byte..end_byte].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(marked) = self.ime_marked_text.as_deref() {
            let len_utf16 = marked.encode_utf16().count();
            let range = self
                .ime_selected_range_utf16
                .clone()
                .map(|r| {
                    let start = r.start.min(len_utf16);
                    let end = r.end.min(len_utf16).max(start);
                    start..end
                })
                .unwrap_or(len_utf16..len_utf16);
            Some(UTF16Selection {
                range,
                reversed: false,
            })
        } else {
            Some(UTF16Selection {
                range: 0..0,
                reversed: false,
            })
        }
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let marked = self.ime_marked_text.as_deref()?;
        let len_utf16 = marked.encode_utf16().count();
        (len_utf16 > 0).then_some(0..len_utf16)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_marked_text.take().is_some() || self.ime_selected_range_utf16.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked_text = None;
        self.ime_selected_range_utf16 = None;
        if !text.is_empty() {
            let role = self.role;
            let committed = text.to_string();
            let shell_weak = self.shell.clone();
            cx.defer(move |cx| {
                if let Some(shell_entity) = shell_weak.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.commit_pane_ime_text(role, &committed, shell_cx);
                    });
                }
            });
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_text.is_empty() {
            self.ime_marked_text = None;
            self.ime_selected_range_utf16 = None;
        } else {
            let len_utf16 = new_text.encode_utf16().count();
            self.ime_marked_text = Some(new_text.to_string());
            self.ime_selected_range_utf16 = Some(new_selected_range.unwrap_or(len_utf16..len_utf16));
        }
        cx.notify();
        let role = self.role;
        let shell_weak = self.shell.clone();
        cx.defer(move |cx| {
            if let Some(shell_entity) = shell_weak.upgrade() {
                shell_entity.update(cx, |shell, shell_cx| {
                    shell.notify_panels(role.dirty_mask(), shell_cx);
                });
            }
        });
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.last_cursor_cell_bounds.or(Some(Bounds {
            origin: element_bounds.origin,
            size: size(px(INITIAL_CELL_WIDTH_PX as f32), px(19.0)),
        }))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell_entity) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        let role = self.role;
        let is_focused = self.focus_handle.is_focused(window);
        self.is_focused = is_focused;
        let props = shell_entity
            .read(cx)
            .terminal_pane_render_props(role, self.cursor_blink_visible);
        let colors = props.colors;
        let render_config = props.render_config;
        let selection_colors = render_config.resolved_selection_colors(colors);
        let hovered_link = (!props.has_open_overlay)
            .then(|| self.hovered_link.clone())
            .flatten();
        let hovered_link_for_paint = hovered_link.clone();
        let hovered_link_active = hovered_link.is_some();
        let ime_marked_text_for_paint = self.ime_marked_text.clone();
        let shaped_row_cache = Rc::clone(&self.shaped_row_cache);
        let focus_handle_for_input = self.focus_handle.clone();
        let pane_entity_for_input = cx.entity();
        let register_ime_handler = !props.has_open_overlay;

        let shell_for_prepaint = self.shell.clone();
        let terminal_surface = canvas(
            move |bounds, window, cx| {
                shell_for_prepaint.upgrade().map(|shell_entity| {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.prepaint_terminal_pane(role, bounds, window, shell_cx)
                    })
                })
            },
            move |bounds, prepaint, window, cx| {
                if register_ime_handler {
                    window.handle_input(
                        &focus_handle_for_input,
                        ElementInputHandler::new(bounds, pane_entity_for_input.clone()),
                        cx,
                    );
                }
                let Some(prepaint) = prepaint else {
                    return;
                };
                if let Some(snapshot) = prepaint.snapshot {
                    let smooth_scroll = prepaint.smooth_scroll.as_ref().map(|prepared| {
                        SmoothScrollFrame {
                            offset_px: prepared.offset_px,
                            edge_row: &prepared.edge_row,
                            edge_selection: prepared
                                .edge_selection
                                .map(|active| (active, selection_colors)),
                        }
                    });
                    let mut fallback_cache = ShapedRowCache::new();
                    let mut borrowed_cache = shaped_row_cache.try_borrow_mut().ok();
                    let active_cache = borrowed_cache.as_deref_mut().unwrap_or(&mut fallback_cache);
                    paint_terminal_snapshot(
                        bounds,
                        prepaint.session_id,
                        &snapshot,
                        colors,
                        &render_config,
                        prepaint.cell_width,
                        is_focused,
                        prepaint
                            .selection
                            .map(|active| (active, selection_colors)),
                        hovered_link_for_paint.as_ref(),
                        smooth_scroll,
                        ime_marked_text_for_paint.as_deref(),
                        active_cache,
                        window,
                        cx,
                    );
                }
            },
        )
        .size_full();

        let shell_hover = self.shell.clone();
        let shell_move = self.shell.clone();
        let shell_left = self.shell.clone();
        let shell_middle = self.shell.clone();
        let shell_right = self.shell.clone();
        let shell_scroll = self.shell.clone();

        let share_accent = terminal_share_accent_color(&props.share_mode, colors);
        let share_badge_label = props.share_mode.badge_text();

        div()
            .id(role.surface_element_id())
            .relative()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .when(role == TerminalPaneRole::Center && props.ambient_top_inset, |el| {
                el.pt(px(AMBIENT_TERMINAL_TOP_INSET_PX))
            })
            .when(role == TerminalPaneRole::Center, |el| {
                el.when_some(share_accent, |el, accent| {
                    el.border_2().border_color(rgb(accent))
                })
            })
            .when(role == TerminalPaneRole::Helper, |el| {
                el.bg(rgb(props.effective_terminal_bg))
                    .when_some(share_accent, |el, accent| {
                        el.border_2().border_color(rgb(accent))
                    })
                    .when(share_accent.is_none(), |el| {
                        el.border_1().border_color(rgb(if props.native_drag_hover {
                            colors.border_accent
                        } else {
                            props.effective_terminal_bg
                        }))
                    })
            })
            .cursor(if props.mouse_hidden_while_typing {
                CursorStyle::None
            } else if hovered_link_active {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            })
            .on_hover(move |hovered: &bool, _window, cx| {
                if !*hovered
                    && let Some(shell_entity) = shell_hover.upgrade()
                {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.clear_pane_hovered_link(role, true, shell_cx);
                    });
                }
            })
            .on_mouse_move(move |event, window, cx| {
                if let Some(shell_entity) = shell_move.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.handle_pane_mouse_move(role, event, window, shell_cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if let Some(shell_entity) = shell_left.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.handle_pane_mouse_down(role, event, window, shell_cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                if let Some(shell_entity) = shell_middle.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.handle_pane_middle_click(role, event, window, shell_cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                if let Some(shell_entity) = shell_right.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.handle_pane_right_click(role, event, window, shell_cx);
                    });
                }
            })
            .on_scroll_wheel(move |event, _window, cx| {
                if let Some(shell_entity) = shell_scroll.upgrade() {
                    shell_entity.update(cx, |shell, shell_cx| {
                        shell.handle_pane_scroll_wheel(role, event, shell_cx);
                    });
                }
            })
            .child(terminal_surface)
            .when_some(share_accent.zip(share_badge_label), |el, (accent, label)| {
                let fg = crate::theme::contrasting_foreground_for_bg(accent);
                el.child(
                    div()
                        .absolute()
                        .top_2()
                        .right_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(accent))
                        .border_1()
                        .border_color(rgb(accent))
                        .shadow_md()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(fg))
                        .whitespace_nowrap()
                        .child(label),
                )
            })
            .when_some(hovered_link, |el, link| {
                el.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .left_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .shadow_md()
                        .max_w(px(TERMINAL_LINK_PREVIEW_MAX_WIDTH_PX))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(format!("⌘ Click · {}", link.url)),
                )
            })
            .into_any_element()
    }
}

impl CockpitShell {
    /// Unified canvas prepaint for both Center and Docked Helper `Entity<TerminalPane>`:
    /// reports drop bounds, updates selection geometry, resizes the bound PTY when dimensions change,
    /// refreshes the cached snapshot when dirty, resolves smooth-scroll frames, and overlays predictive echo for Center.
    pub(crate) fn prepaint_terminal_pane(
        &mut self,
        role: TerminalPaneRole,
        bounds: Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TerminalPanePrepaint {
        let cell_width = self.cached_or_measure_cell_width(window);
        let cell_width_px = f32::from(cell_width);
        match role {
            TerminalPaneRole::Center => {
                self.record_stage_local_bounds(bounds, cx);
            }
            TerminalPaneRole::Helper => {
                self.terminal_drop_bridge
                    .set_helper_bounds(macos_window::StageLocalBounds {
                        x: f32::from(bounds.origin.x),
                        y: f32::from(bounds.origin.y),
                        width: f32::from(bounds.size.width),
                        height: f32::from(bounds.size.height),
                    });
                self.sync_terminal_drop_bridge_acceptance(cx);
            }
        }
        let previous_error = self.last_error.clone();
        let line_height_px = self.active_terminal_line_height_px();
        let padding_x_px = f32::from(clamp_terminal_padding_px(
            self.app_settings.terminal.padding_x_px,
        ));
        let padding_y_px = f32::from(clamp_terminal_padding_px(
            self.app_settings.terminal.padding_y_px,
        ));
        let pane_entity = self.pane_entity(role).clone();
        pane_entity.update(cx, |pane, _| {
            pane.selection.update_geometry_with_padding(
                bounds,
                cell_width_px,
                line_height_px,
                padding_x_px,
                padding_y_px,
            );
        });

        let session_id = self.pane_session_id(role);
        let Some(session_id) = session_id else {
            let cleared = pane_entity.update(cx, |pane, _| {
                pane.cached_snapshot = None;
                pane.snapshot_dirty = false;
                pane.scroll.reset();
                pane.selection.clear()
            });
            if cleared {
                cx.notify();
            }
            return TerminalPanePrepaint {
                cell_width,
                session_id: None,
                snapshot: None,
                selection: None,
                smooth_scroll: None,
            };
        };

        let width_px = f32::from(bounds.size.width);
        let height_px = f32::from(bounds.size.height);
        let mut needs_notify = false;
        let min_usable_width = padding_x_px * 2.0 + 1.0;
        let min_usable_height = padding_y_px * 2.0 + 1.0;
        if width_px >= min_usable_width && height_px >= min_usable_height {
            let target_size = compute_terminal_size_from_pixels_with_padding(
                width_px,
                height_px,
                cell_width_px,
                line_height_px,
                padding_x_px,
                padding_y_px,
            );
            match role {
                TerminalPaneRole::Center => {
                    let previous_size = self.runtime.viewport_size();
                    self.runtime.set_timestamp_ms(self.elapsed_ms());
                    match self.runtime.resize_viewport(target_size) {
                        Ok(()) => {
                            if target_size != previous_size {
                                let had_menu = pane_entity.update(cx, |pane, _| {
                                    let had_menu = pane.selection.dismiss_context_menu();
                                    pane.selection.clear();
                                    had_menu
                                });
                                if had_menu {
                                    needs_notify = true;
                                }
                            }
                            pane_entity.update(cx, |pane, _| {
                                pane.last_viewport_size = Some(target_size);
                                if pane.cached_snapshot.as_ref().is_none_or(|snap| {
                                    snap.cols != target_size.cols()
                                        || snap.rows != target_size.rows()
                                }) {
                                    pane.snapshot_dirty = true;
                                }
                            });
                        }
                        Err(err) => {
                            self.set_last_error("terminal_pane.resize_center", err.to_string());
                        }
                    }
                }
                TerminalPaneRole::Helper => {
                    let prev_size = pane_entity.read(cx).last_viewport_size;
                    if prev_size != Some(target_size) {
                        self.runtime.set_timestamp_ms(self.elapsed_ms());
                        match self.runtime.resize_session(session_id, target_size) {
                            Ok(()) => {
                                let had_menu = pane_entity.update(cx, |pane, _| {
                                    pane.last_viewport_size = Some(target_size);
                                    pane.snapshot_dirty = true;
                                    let had_menu = pane.selection.dismiss_context_menu();
                                    pane.selection.clear();
                                    had_menu
                                });
                                if had_menu {
                                    needs_notify = true;
                                }
                            }
                            Err(err) => {
                                self.set_last_error("terminal_pane.resize_helper", err.to_string());
                            }
                        }
                    }
                }
            }
        }

        let needs_snapshot = {
            let pane = pane_entity.read(cx);
            pane.snapshot_dirty || pane.cached_snapshot.is_none()
        };
        if needs_snapshot {
            pane_entity.update(cx, |pane, _| {
                pane.cached_snapshot = None;
                pane.scroll.prune_below_edge_cache();
            });
            let fetch_result = match role {
                TerminalPaneRole::Center => self.runtime.active_snapshot_shared(),
                TerminalPaneRole::Helper => self.runtime.snapshot_session_shared(session_id),
            };
            match fetch_result {
                Ok(snapshot) => {
                    pane_entity.update(cx, |pane, _| {
                        pane.cached_snapshot = snapshot;
                        pane.snapshot_dirty = false;
                    });
                }
                Err(err) => {
                    self.set_last_error("terminal_pane.snapshot", err.to_string());
                    pane_entity.update(cx, |pane, _| {
                        pane.cached_snapshot = None;
                    });
                }
            }
            let now_ms = self.elapsed_ms();
            let window_is_active = self.window_is_active;
            let cursor_blink = self.app_settings.terminal.cursor_blink;
            let armed_blink = pane_entity.update(cx, |pane, _| {
                if pane.should_blink_cursor(window_is_active, cursor_blink) {
                    if pane.cursor_blink_next_toggle_ms.is_none() {
                        pane.cursor_blink_next_toggle_ms =
                            Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                        return true;
                    }
                } else {
                    pane.clear_cursor_blink();
                }
                false
            });
            if armed_blink {
                self.reschedule_deadline_timer_if_sooner(cx);
            }
        }

        if needs_notify || self.last_error != previous_error {
            cx.notify();
        }
        let (snapshot, selection, smooth_scroll) = pane_entity.update(cx, |pane, _| {
            let snapshot = pane.cached_snapshot.clone();
            let selection = snapshot.as_deref().and_then(|snap| {
                pane.selection
                    .clear_if_evicted(Some(session_id), snap.scrollback);
                pane.selection.selection_for(Some(session_id), snap)
            });
            let smooth_scroll = pane.scroll.resolve_smooth_scroll_frame(
                Some(session_id),
                snapshot.as_deref(),
                line_height_px,
                &pane.selection,
                |sid| match self.runtime.terminal(sid)?.is_viewport_at_bottom() {
                    Ok(at_bottom) => Some(at_bottom),
                    Err(err) => {
                        eprintln!(
                            "owo-mux failed to read the viewport position for smooth scrolling: {err}"
                        );
                        None
                    }
                },
                |sid, above, snap| self.read_viewport_edge_row(sid, above, snap),
            );
            let scroll_offset_px = smooth_scroll.as_ref().map_or(0.0, |frame| frame.offset_px);
            pane.selection.set_scroll_offset_px(scroll_offset_px);
            pane.last_cursor_cell_bounds = snapshot.as_deref().map(|snap| {
                let cursor_col = snap.cursor.col.min(snap.cols.saturating_sub(1));
                let cursor_row = snap.cursor.row.min(snap.rows.saturating_sub(1));
                Bounds {
                    origin: point(
                        bounds.origin.x + px(padding_x_px) + cell_width * f32::from(cursor_col),
                        bounds.origin.y
                            + px(padding_y_px + scroll_offset_px)
                            + px(line_height_px * f32::from(cursor_row)),
                    ),
                    size: size(cell_width, px(line_height_px)),
                }
            });
            (snapshot, selection, smooth_scroll)
        });
        TerminalPanePrepaint {
            cell_width,
            session_id: Some(session_id),
            snapshot,
            selection,
            smooth_scroll,
        }
    }

    /// Routes discrete line or smooth pixel scroll-wheel events for `role` (`Center` or `Helper`)
    /// to TUI wheel reporting (`64`/`65`), `DECSET 1007` (`ALT_SCROLL`) Up/Down arrows on the alternate
    /// screen, or local viewport scrollback.
    pub(crate) fn handle_pane_scroll_wheel(
        &mut self,
        role: TerminalPaneRole,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some(session_id) = self.pane_session_id(role) else {
            return;
        };
        let scroll_multiplier = f32::from(clamp_mouse_scroll_multiplier(
            self.app_settings.terminal.mouse_scroll_multiplier,
        ));
        let mouse_tracking = self.query_pane_mouse_tracking(role, cx);
        let mouse_tracking_wheel = mouse_tracking && !event.modifiers.shift;
        let line_height_px = self.active_terminal_line_height_px();
        let (delta_lines, painted_offset_px, is_precise) =
            self.pane_entity(role).update(cx, |pane, _| {
                let painted_offset_px = pane.selection.scroll_offset_px();
                let (delta_lines, remainder) = wheel_scroll_lines(
                    event,
                    pane.scroll.pixel_remainder,
                    painted_offset_px != 0.0,
                    mouse_tracking_wheel,
                    scroll_multiplier,
                    line_height_px,
                );
                let is_precise =
                    matches!(event.delta, ScrollDelta::Pixels(_)) && !mouse_tracking_wheel;
                pane.scroll
                    .record_wheel_for_session(session_id, remainder, is_precise);
                (delta_lines, painted_offset_px, is_precise)
            });

        let Some(inverted_delta) = delta_lines.checked_neg() else {
            return;
        };
        if inverted_delta == 0 {
            if is_precise || painted_offset_px != 0.0 {
                self.notify_panels(role.scroll_dirty_mask(false), cx);
            }
            return;
        }
        self.clear_pane_hovered_link(role, false, cx);

        if mouse_tracking && !event.modifiers.shift {
            let hit = {
                let pane = self.pane_entity(role).read(cx);
                pane.cached_snapshot.as_deref().and_then(|snapshot| {
                    pane.selection
                        .mouse_surface_and_position(event.position, snapshot)
                })
            };
            if let Some((surface, surface_x_px, surface_y_px, cell)) = hit {
                let wheel_button = if delta_lines > 0 {
                    TerminalMouseButton::ScrollUp
                } else {
                    TerminalMouseButton::ScrollDown
                };
                let steps = delta_lines
                    .unsigned_abs()
                    .min(MAX_MOUSE_WHEEL_STEPS_PER_EVENT);
                let mouse_event = TerminalMouseEvent {
                    action: TerminalMouseAction::Press,
                    button: Some(wheel_button),
                    modifiers: to_key_modifiers(event.modifiers),
                    surface_x_px,
                    surface_y_px,
                    cell,
                    any_button_pressed: false,
                };
                self.forward_coalesced_mouse_report(role, mouse_event, surface, steps, cx);
                if painted_offset_px != 0.0 {
                    self.notify_panels(role.scroll_dirty_mask(false), cx);
                }
            }
            return;
        }

        if !mouse_tracking && !event.modifiers.shift {
            match self.runtime.send_alt_scroll_to_session(session_id, delta_lines) {
                Ok(true) => {
                    self.last_error = None;
                    self.mark_pane_snapshot_dirty(role, cx);
                    self.notify_panels(role.scroll_dirty_mask(false), cx);
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    self.set_last_error("terminal_pane.alt_scroll", err.to_string());
                    cx.notify();
                    return;
                }
            }
        }

        // Positive trackpad/wheel y scrolls up into scrollback, which Ghostty represents as negative delta.
        match self
            .runtime
            .scroll_session_viewport(session_id, TerminalScroll::Delta(inverted_delta))
        {
            Ok(()) => {
                self.last_error = None;
                let dismissed_context_menu = self.pane_entity(role).update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.dismiss_context_menu()
                });
                self.reschedule_deadline_timer_if_sooner(cx);
                self.notify_panels(role.scroll_dirty_mask(dismissed_context_menu), cx);
            }
            Err(err) => {
                self.set_last_error("terminal_pane.scroll", err.to_string());
                cx.notify();
            }
        }
    }

    /// Reads the row just past `snapshot`'s top (`above`) or bottom edge in its palette; a read error only logs,
    /// since the frame still paints correctly at whole rows.
    fn read_viewport_edge_row(
        &self,
        session_id: SessionId,
        above: bool,
        snapshot: &TerminalSnapshot,
    ) -> Option<Arc<TerminalSnapshot>> {
        match self.runtime.terminal(session_id)?.viewport_edge_row(above) {
            Ok(row) => row.map(|row| {
                Arc::new(TerminalSnapshot {
                    palette: snapshot.palette,
                    ..row
                })
            }),
            Err(err) => {
                eprintln!("owo-mux failed to read the smooth-scroll edge row: {err}");
                None
            }
        }
    }

    /// Renders a clickable terminal context-menu action row that executes `on_click`, dismisses the menu, and notifies GPUI.
    fn render_terminal_context_menu_action(
        &self,
        id: &'static str,
        label: &'static str,
        shortcut_hint: Option<&'static str>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.theme_colors;
        div()
            .id(id)
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(rgb(colors.text_primary))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    on_click(shell, window, cx);
                    let _ = shell.dismiss_all_terminal_context_menus(cx);
                    cx.notify();
                }),
            )
            .child(label)
            .when_some(shortcut_hint, |el, hint| {
                el.child(div().text_color(rgb(colors.text_muted)).child(hint))
            })
            .into_any_element()
    }

    /// Renders a muted, non-interactive terminal context-menu row explaining an unavailable capability.
    fn render_terminal_context_menu_disabled(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
    ) -> AnyElement {
        let colors = self.theme_colors;
        div()
            .id(id)
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(rgb(colors.text_muted))
            .child(label)
            .child(div().text_color(rgb(colors.text_muted)).child(hint))
            .into_any_element()
    }

    /// Renders a smart-copy menu row that moves the payload out of `role`'s open context menu on click without per-frame clones.
    fn render_terminal_context_menu_copy_from_state(
        &self,
        role: TerminalPaneRole,
        id: &'static str,
        label: &'static str,
        extract: fn(TerminalContextMenuState) -> Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_terminal_context_menu_action(
            id,
            label,
            None,
            move |shell, _, cx| {
                let menu = shell
                    .pane_entity(role)
                    .update(cx, |pane, _| pane.selection.take_context_menu());
                if let Some(menu) = menu
                    && let Some(text) = extract(menu)
                {
                    shell.copy_text_to_clipboard(text, cx);
                }
            },
            cx,
        )
    }

    /// Renders the dynamically sized, viewport-clamped terminal right-click smart-copy context menu for `role`.
    pub(crate) fn render_terminal_context_menu(
        &self,
        role: TerminalPaneRole,
        menu: &TerminalContextMenuState,
        viewport_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        /// Horizontal divider separating smart-copy actions from Paste.
        const SMART_CONTEXT_MENU_DIVIDER_COUNT: usize = 1;

        let colors = self.theme_colors;
        let has_selection = self
            .pane_entity(role)
            .read(cx)
            .selection
            .has_selection_for(self.pane_session_id(role));

        let mut copy_rows: Vec<AnyElement> = Vec::new();
        if has_selection {
            copy_rows.push(self.render_terminal_context_menu_action(
                "terminal-context-copy",
                "Copy",
                Some("⌘C"),
                move |shell, _, cx| shell.copy_selected_pane_text(role, cx),
                cx,
            ));
            if menu.markdown_copy {
                copy_rows.push(self.render_terminal_context_menu_action(
                    "terminal-context-copy-markdown",
                    "Copy as Markdown",
                    Some("⌥⇧⌘C"),
                    move |shell, _, cx| shell.copy_selected_pane_text_as_markdown(role, cx),
                    cx,
                ));
            }
        }
        match &menu.target {
            Some(SmartCopyTarget::Url(url)) => {
                copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                    role,
                    "terminal-context-copy-url",
                    "Copy URL",
                    |state| match state.target {
                        Some(SmartCopyTarget::Url(uri)) => Some(uri),
                        _ => None,
                    },
                    cx,
                ));
                if is_safe_openable_url(url) {
                    copy_rows.push(self.render_terminal_context_menu_action(
                        "terminal-context-open-url",
                        "Open URL",
                        Some("⌘Click"),
                        move |shell, _, cx| {
                            let state = shell
                                .pane_entity(role)
                                .update(cx, |pane, _| pane.selection.take_context_menu());
                            if let Some(state) = state
                                && let Some(SmartCopyTarget::Url(uri)) = state.target
                                && is_safe_openable_url(&uri)
                            {
                                shell.last_error = None;
                                cx.open_url(&uri);
                            }
                        },
                        cx,
                    ));
                }
            }
            Some(SmartCopyTarget::Path(_)) => {
                copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                    role,
                    "terminal-context-copy-path",
                    "Copy Path",
                    |state| match state.target {
                        Some(SmartCopyTarget::Path(path)) => Some(path),
                        _ => None,
                    },
                    cx,
                ));
            }
            None => {}
        }
        let can_open_html_in_browser = match &menu.target {
            Some(SmartCopyTarget::Url(url)) => file_url_to_html_path(url).is_some(),
            Some(SmartCopyTarget::Path(path)) => normalize_html_artifact_path(path).is_some(),
            None => false,
        };
        if can_open_html_in_browser {
            copy_rows.push(self.render_terminal_context_menu_action(
                "terminal-context-open-in-browser",
                "Open in Browser",
                None,
                move |shell, _, cx| {
                    let state = shell
                        .pane_entity(role)
                        .update(cx, |pane, _| pane.selection.take_context_menu());
                    if let Some(state) = state
                        && let Some(target) = state.target
                    {
                        shell.open_smart_target_in_browser(target, cx);
                    }
                },
                cx,
            ));
        }
        if menu.word.is_some() {
            copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                role,
                "terminal-context-copy-word",
                "Copy Word",
                |state| state.word,
                cx,
            ));
        }
        if menu.line.is_some() {
            copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                role,
                "terminal-context-copy-line",
                "Copy Line",
                |state| state.line,
                cx,
            ));
        }
        copy_rows.push(if menu.output_block.is_some() {
            self.render_terminal_context_menu_copy_from_state(
                role,
                "terminal-context-copy-output",
                "Copy Last Output",
                |state| state.output_block,
                cx,
            )
        } else {
            self.render_terminal_context_menu_disabled(
                "terminal-context-copy-output",
                "Copy Last Output",
                "(requires OSC 133)",
            )
        });
        copy_rows.push(self.render_terminal_context_menu_action(
            "terminal-context-copy-visible",
            "Copy Visible Screen",
            Some("⌘⇧C"),
            move |shell, _, cx| shell.copy_visible_pane_text(role, cx),
            cx,
        ));

        let paste_row = self.render_terminal_context_menu_action(
            "terminal-context-paste",
            "Paste",
            Some("⌘V"),
            move |shell, window, cx| shell.paste_clipboard_to_pane(role, window, cx),
            cx,
        );

        let total_items = copy_rows.len().saturating_add(1);
        let menu_height =
            estimate_terminal_context_menu_height(total_items, SMART_CONTEXT_MENU_DIVIDER_COUNT);
        let (menu_x, menu_y) = clamp_menu_origin(
            f32::from(menu.position.x),
            f32::from(menu.position.y),
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            menu_height,
            f32::from(viewport_size.width),
            f32::from(viewport_size.height),
        );

        div()
            .id("terminal-context-menu")
            .occlude()
            .absolute()
            .left(px(menu_x))
            .top(px(menu_y))
            .w(px(TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX))
            .py_1()
            .rounded_md()
            .bg(rgb(colors.bg_panel))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Middle, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .children(copy_rows)
            .child(div().h_px().my_1().bg(rgb(colors.border_subtle)))
            .child(paste_row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_mux_core::{Host, HostId};

    #[test]
    fn terminal_pane_role_maps_surface_ids_drop_targets_dirty_masks_and_sessions()
    -> Result<(), owo_mux_core::CoreError> {
        assert_eq!(
            TerminalPaneRole::Center.surface_element_id(),
            "terminal-surface-wrapper"
        );
        assert_eq!(
            TerminalPaneRole::Helper.surface_element_id(),
            "right-drawer-helper-terminal"
        );
        assert_eq!(
            TerminalPaneRole::Center.drop_target(),
            TerminalDropTarget::CenterTerminal
        );
        assert_eq!(
            TerminalPaneRole::Helper.drop_target(),
            TerminalDropTarget::HelperTerminal
        );
        assert_eq!(
            TerminalPaneRole::Center.dirty_mask(),
            PanelDirtyMask::TERMINAL
        );
        assert_eq!(
            TerminalPaneRole::Helper.dirty_mask(),
            PanelDirtyMask::RIGHT_DRAWER
        );
        assert_eq!(
            TerminalPaneRole::Helper.scroll_dirty_mask(true),
            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SHELL_CHROME)
        );

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let center_id = controller.create_session(&HostId::new("local"), "Main".into(), None)?;
        let helper_id =
            controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
        controller.set_session_helper(helper_id, true)?;
        controller.focus_session(center_id)?;

        assert_eq!(
            TerminalPaneRole::Center.session_id(&controller),
            Some(center_id)
        );
        assert_eq!(
            TerminalPaneRole::Helper.session_id(&controller),
            Some(helper_id)
        );
        Ok(())
    }

    #[test]
    fn terminal_scroll_controller_resets_and_prunes_below_edge_cache() {
        let sid_a = SessionId::new(1);
        let sid_b = SessionId::new(2);
        let mut scroll = PaneScrollState::default();
        scroll.record_wheel_for_session(sid_a, 6.5, true);
        assert_eq!(scroll.pixel_remainder, 6.5);
        assert!(scroll.remainder_is_precise);
        assert!(scroll.anchor.is_none());

        scroll.smooth_scroll_edge = Some(((sid_a, false, TerminalScrollback::default()), None));
        scroll.prune_below_edge_cache();
        assert!(scroll.smooth_scroll_edge.is_none());

        scroll.smooth_scroll_edge = Some(((sid_a, true, TerminalScrollback::default()), None));
        scroll.prune_below_edge_cache();
        assert!(scroll.smooth_scroll_edge.is_some());

        // Self-invalidation on session switch prevents cross-session edge bleed.
        scroll.smooth_scroll_edge = None;
        let snap_a = TerminalSnapshot::blank(80, 24);
        let snap_b = TerminalSnapshot::blank(80, 24);
        let selection = TerminalSelectionState::new(8.0);
        let edge_a = Arc::new(TerminalSnapshot::blank(80, 1));
        let first = scroll.resolve_smooth_scroll_frame(
            Some(sid_a),
            Some(&snap_a),
            19.0,
            &selection,
            |_| Some(false),
            |_, _, _| Some(Arc::clone(&edge_a)),
        );
        assert!(first.is_some());
        let switched = scroll.resolve_smooth_scroll_frame(
            Some(sid_b),
            Some(&snap_b),
            19.0,
            &selection,
            |_| Some(false),
            |_, _, _| Some(Arc::clone(&edge_a)),
        );
        assert!(switched.is_none());
        assert_eq!(scroll.pixel_remainder, 0.0);

        // Self-invalidation on grid resize or line-height change.
        scroll.record_wheel_for_session(sid_a, 4.0, true);
        assert!(
            scroll
                .resolve_smooth_scroll_frame(
                    Some(sid_a),
                    Some(&snap_a),
                    19.0,
                    &selection,
                    |_| Some(false),
                    |_, _, _| Some(Arc::clone(&edge_a)),
                )
                .is_some()
        );
        let resized = TerminalSnapshot::blank(100, 30);
        assert!(
            scroll
                .resolve_smooth_scroll_frame(
                    Some(sid_a),
                    Some(&resized),
                    19.0,
                    &selection,
                    |_| Some(false),
                    |_, _, _| Some(Arc::clone(&edge_a)),
                )
                .is_none()
        );

        scroll.reset();
        assert_eq!(scroll.pixel_remainder, 0.0);
        assert!(!scroll.remainder_is_precise);
        assert!(scroll.smooth_scroll_edge.is_none());
        assert!(scroll.anchor.is_none());
    }

    #[test]
    fn utf16_offset_conversion_handles_ascii_cjk_and_surrogate_pairs() {
        let text = "a日😀z";
        assert_eq!(utf16_offset_to_utf8(text, 0), 0);
        assert_eq!(utf16_offset_to_utf8(text, 1), 1);
        assert_eq!(utf16_offset_to_utf8(text, 2), 4);
        assert_eq!(utf16_offset_to_utf8(text, 4), 8);
        assert_eq!(utf16_offset_to_utf8(text, 5), 9);
        assert_eq!(utf16_offset_to_utf8(text, 99), text.len());
    }

    #[test]
    fn drag_autoscroll_tick_routes_dirty_mask_by_pane_role() {
        assert_eq!(
            drag_autoscroll_tick(TerminalPaneRole::Center, 2, None),
            DragAutoscrollTick::Scroll {
                lines: 2,
                dirty: PanelDirtyMask::TERMINAL,
            }
        );
        assert_eq!(
            drag_autoscroll_tick(TerminalPaneRole::Helper, -3, Some(DRAG_AUTOSCROLL_INTERVAL)),
            DragAutoscrollTick::Scroll {
                lines: -3,
                dirty: PanelDirtyMask::RIGHT_DRAWER,
            }
        );
        assert_eq!(
            drag_autoscroll_tick(TerminalPaneRole::Helper, 1, Some(Duration::from_millis(5))),
            DragAutoscrollTick::Wait
        );
        assert_eq!(
            drag_autoscroll_tick(TerminalPaneRole::Helper, 0, None),
            DragAutoscrollTick::Stop
        );
    }

    #[test]
    fn terminal_share_accent_color_maps_watch_amber_and_drive_red() {
        let colors = ThemeColors::default();
        assert_eq!(
            terminal_share_accent_color(&owo_mux_core::SessionShareMode::None, colors),
            None
        );
        assert_eq!(
            terminal_share_accent_color(
                &owo_mux_core::SessionShareMode::Watch {
                    peer_label: Some("alice".into()),
                },
                colors,
            ),
            Some(colors.context_warn)
        );
        assert_eq!(
            terminal_share_accent_color(
                &owo_mux_core::SessionShareMode::Drive { peer_label: None },
                colors,
            ),
            Some(colors.status_error)
        );
    }

    #[test]
    fn helper_terminal_surface_has_no_inner_focus_border() -> Result<(), owo_mux_core::CoreError> {
        let prod = include_str!("terminal_pane.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing prod section"))?;
        let helper_start = prod
            .find(".when(role == TerminalPaneRole::Helper, |el| {")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing helper render block"))?;
        let cursor_start = prod[helper_start..]
            .find(".cursor(")
            .map(|offset| helper_start + offset)
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing cursor block"))?;
        let helper_block = &prod[helper_start..cursor_start];

        assert!(
            !helper_block.contains("colors.helper_accent"),
            "Helper terminal surface must not draw an inner square focus border"
        );
        assert!(
            !helper_block.contains("is_focused"),
            "Helper terminal focus highlight belongs on the rounded right-drawer-body-card"
        );
        assert!(helper_block.contains("share_accent"));
        assert!(helper_block.contains("props.native_drag_hover"));
        assert!(helper_block.contains("colors.border_accent"));
        Ok(())
    }
}
