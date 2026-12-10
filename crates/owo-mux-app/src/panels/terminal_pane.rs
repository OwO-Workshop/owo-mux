use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, FocusHandle, Focusable, MouseButton, Pixels,
    Point, Render, ScrollDelta, ScrollWheelEvent, Size, Subscription, Task, WeakEntity, Window,
    canvas, div, prelude::*, px, rgb,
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
use crate::panels::sidebar::HELPER_ACCENT_PURPLE;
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

/// Edge row read for `(above, viewport position)`; `None` inside when no row exists past that edge.
pub(crate) type CachedEdgeRow = ((bool, TerminalScrollback), Option<Arc<TerminalSnapshot>>);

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

/// Per-pane trackpad smooth-scroll remainder, precision flag, edge-row cache, and anchor tracker.
#[derive(Debug, Default)]
pub(crate) struct TerminalScrollController {
    /// Sub-line vertical scroll remainder carried across high-resolution macOS trackpad wheel events.
    pub(crate) pixel_remainder: f32,
    /// `true` while `pixel_remainder` may paint as a pixel offset: trackpad (pixel) deltas outside mouse reporting.
    pub(crate) remainder_is_precise: bool,
    /// Row past the viewport edge revealed by the painted offset, keyed by edge (`true`: above) and viewport position.
    /// A row below can sit in the active area, so a snapshot refetch drops it; rows above are settled scrollback.
    pub(crate) smooth_scroll_edge: Option<CachedEdgeRow>,
    /// Viewport top and live-bottom state the remainder was last painted against; `None` after a wheel event.
    pub(crate) smooth_scroll_anchor: Option<(u64, bool)>,
}

impl TerminalScrollController {
    /// Resets all smooth-scroll state to whole-row alignment (e.g. on session switch or respawn).
    pub(crate) fn reset(&mut self) {
        self.pixel_remainder = 0.0;
        self.remainder_is_precise = false;
        self.smooth_scroll_edge = None;
        self.smooth_scroll_anchor = None;
    }

    /// Drops any cached below-viewport edge row on snapshot refresh while preserving settled scrollback rows above.
    pub(crate) fn prune_below_edge_cache(&mut self) {
        self.smooth_scroll_edge = self
            .smooth_scroll_edge
            .take()
            .filter(|((above, _), _)| *above);
    }

    /// Records the remainder and precision from a scroll-wheel event and clears the non-wheel movement anchor.
    pub(crate) fn record_wheel(&mut self, remainder: f32, is_precise: bool) {
        self.pixel_remainder = remainder;
        self.remainder_is_precise = is_precise;
        self.smooth_scroll_anchor = None;
    }

    /// Resolves the trackpad scroll remainder into the pixel offset and revealed edge row to paint.
    /// Pins to whole rows for wheel deltas, mouse reporting, non-wheel jumps, and edges with no row past them.
    pub(crate) fn resolve_smooth_scroll_frame<FBottom, FEdge>(
        &mut self,
        session_id: Option<SessionId>,
        snapshot: Option<&TerminalSnapshot>,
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
        let at_bottom = is_viewport_at_bottom(session_id)?;
        let anchor = (snapshot.scrollback.viewport_top, at_bottom);
        if viewport_moved_without_wheel(self.smooth_scroll_anchor.replace(anchor), anchor) {
            self.pixel_remainder = 0.0;
            return None;
        }
        let key = (offset_px > 0.0, snapshot.scrollback);
        let edge_row = match &self.smooth_scroll_edge {
            Some((cached_key, row)) if *cached_key == key => row.clone(),
            _ => {
                let row = read_edge_row(session_id, key.0, snapshot);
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
    pub(crate) scroll: TerminalScrollController,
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
            scroll: TerminalScrollController::default(),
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

    /// Resets snapshot, viewport size, scroll remainder, and selection when rebinding or respawning a session.
    pub(crate) fn reset_for_session_change(&mut self) {
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        self.last_viewport_size = None;
        self.scroll.reset();
        self.hovered_link = None;
        self.drag_autoscroll = None;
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
        let shaped_row_cache = Rc::clone(&self.shaped_row_cache);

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
            .when(role == TerminalPaneRole::Helper, |el| {
                el.bg(rgb(props.effective_terminal_bg))
                    .border_1()
                    .border_color(rgb(if props.native_drag_hover {
                        colors.border_accent
                    } else if is_focused {
                        HELPER_ACCENT_PURPLE
                    } else {
                        props.effective_terminal_bg
                    }))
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
                                self.predictive_echo.rollback();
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
                            self.last_error = Some(err.to_string());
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
                                self.last_error = Some(err.to_string());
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
                    self.last_error = Some(err.to_string());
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
            pane.selection
                .set_scroll_offset_px(smooth_scroll.as_ref().map_or(0.0, |frame| frame.offset_px));
            (snapshot, selection, smooth_scroll)
        });
        let snapshot = if role == TerminalPaneRole::Center {
            let now_ms = self.elapsed_ms();
            snapshot.map(|real| {
                self.predictive_echo
                    .reconcile(Some(session_id), &real, now_ms);
                self.predictive_echo.overlay(Some(session_id), real)
            })
        } else {
            snapshot
        };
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
        self.runtime.cancel_pending_prompt_edits();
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
                pane.scroll.record_wheel(remainder, is_precise);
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

        if !mouse_tracking {
            match self.runtime.send_alt_scroll_to_session(session_id, delta_lines) {
                Ok(true) => {
                    self.last_error = None;
                    self.mark_pane_snapshot_dirty(role, cx);
                    self.notify_panels(role.scroll_dirty_mask(false), cx);
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    self.last_error = Some(err.to_string());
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
                self.last_error = Some(err.to_string());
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
        let mut scroll = TerminalScrollController::default();
        scroll.record_wheel(6.5, true);
        assert_eq!(scroll.pixel_remainder, 6.5);
        assert!(scroll.remainder_is_precise);
        assert!(scroll.smooth_scroll_anchor.is_none());

        scroll.smooth_scroll_edge = Some(((false, TerminalScrollback::default()), None));
        scroll.prune_below_edge_cache();
        assert!(scroll.smooth_scroll_edge.is_none());

        scroll.smooth_scroll_edge = Some(((true, TerminalScrollback::default()), None));
        scroll.prune_below_edge_cache();
        assert!(scroll.smooth_scroll_edge.is_some());

        scroll.reset();
        assert_eq!(scroll.pixel_remainder, 0.0);
        assert!(!scroll.remainder_is_precise);
        assert!(scroll.smooth_scroll_edge.is_none());
        assert!(scroll.smooth_scroll_anchor.is_none());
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
}
