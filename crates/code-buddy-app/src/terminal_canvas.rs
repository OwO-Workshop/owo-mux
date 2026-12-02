use code_buddy_core::{
    SessionId, SmartCopyTarget, TerminalCellPoint, TerminalGridGeometry, TerminalMouseButton,
    TerminalMouseSurface, TerminalRgb, TerminalRow, TerminalSelection, TerminalSelectionMode,
    TerminalSize, TerminalSnapshot, extract_selected_text, hit_test_terminal_cell,
    is_safe_openable_url, resolve_smart_copy_target,
};
use gpui::{
    App, Bounds, ContentMask, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Point,
    SharedString, Size, TextRun, UnderlineStyle, Window, fill, outline, px, rgb,
};

use crate::theme::{
    TERMINAL_CONTEXT_MENU_HEIGHT_PX, TERMINAL_CONTEXT_MENU_MARGIN_PX,
    TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX, TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX,
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX, TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
    TerminalSelectionColors,
};

/// Default monospace font family on macOS for terminal cells.
pub const TERMINAL_FONT_FAMILY: &str = "Menlo";
/// Terminal font size in logical pixels (standard crisp Retina terminal size).
pub const TERMINAL_FONT_SIZE_PX: f32 = 13.0;
/// Terminal line height in logical pixels (~1.46x font size for comfortable line spacing).
pub const TERMINAL_LINE_HEIGHT_PX: f32 = 19.0;
/// Inner horizontal/vertical padding around the terminal cell grid.
pub const TERMINAL_PADDING_PX: f32 = 10.0;
/// Fallback monospace advance width when CoreText reports zero width.
const FALLBACK_CELL_WIDTH_PX: f32 = 7.8;
/// Minimum terminal grid width in columns.
const MIN_TERMINAL_COLS: u16 = 1;
/// Minimum terminal grid height in rows.
const MIN_TERMINAL_ROWS: u16 = 1;
/// Maximum terminal grid columns clamped against pathological window bounds.
const MAX_TERMINAL_COLS: u16 = 512;
/// Maximum terminal grid rows clamped against pathological window bounds.
const MAX_TERMINAL_ROWS: u16 = 256;
/// Maximum pixel dimension for a single glyph cell when reporting `winsize`.
const MAX_CELL_DIMENSION_PX: f32 = 256.0;
/// Maximum logical canvas pixel dimension passed to `TerminalMouseSurface` (fits comfortably in `u16` / Retina 16K bounds).
const MAX_MOUSE_SURFACE_DIMENSION_PX: f32 = 65_535.0;
/// Alpha opacity of the focused block cursor so the character underneath stays legible.
const FOCUSED_CURSOR_OPACITY: f32 = 0.65;
/// Underline stroke thickness in logical pixels.
const UNDERLINE_THICKNESS_PX: f32 = 1.0;

/// Cached pixel metrics for painting one terminal frame.
#[derive(Clone, Copy)]
struct GridRenderMetrics {
    /// Left pixel origin of column 0 inside the padded canvas.
    origin_x: Pixels,
    /// Measured monospace cell advance width in pixels.
    cell_width: Pixels,
    /// Fixed row height in pixels.
    line_height: Pixels,
    /// Terminal font size in pixels.
    font_size: Pixels,
}

/// Style key grouping contiguous narrow cells into a single shaped `TextRun`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct TextRunStyleKey {
    /// Resolved foreground color for the run.
    fg: TerminalRgb,
    /// Whether the run uses bold font weight.
    bold: bool,
    /// Whether the run uses italic font style.
    italic: bool,
    /// Whether the run renders a single-line underline.
    underline: bool,
}

/// Converts logical panel bounds and measured font cell geometry into a validated `TerminalSize`.
pub fn compute_terminal_size_from_pixels(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
) -> TerminalSize {
    let clamped_cell_width = if cell_width_px.is_finite() && cell_width_px >= 1.0 {
        cell_width_px
    } else {
        FALLBACK_CELL_WIDTH_PX
    };
    let clamped_cell_height = if line_height_px.is_finite() && line_height_px >= 1.0 {
        line_height_px
    } else {
        TERMINAL_LINE_HEIGHT_PX
    };

    let usable_width = (width_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);
    let usable_height = (height_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);

    let cols = clamp_dimension(
        (usable_width / clamped_cell_width).floor(),
        MIN_TERMINAL_COLS,
        MAX_TERMINAL_COLS,
    );
    let rows = clamp_dimension(
        (usable_height / clamped_cell_height).floor(),
        MIN_TERMINAL_ROWS,
        MAX_TERMINAL_ROWS,
    );

    let cell_width_u32 = clamped_cell_width.round().clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;
    let cell_height_u32 = clamped_cell_height
        .round()
        .clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;

    TerminalSize::new_clamped(cols, rows, cell_width_u32, cell_height_u32)
}

/// Clamps a floating-point grid dimension into `[min, max]`, mapping non-finite values to `min`.
fn clamp_dimension(raw: f32, min: u16, max: u16) -> u16 {
    if !raw.is_finite() || raw < f32::from(min) {
        return min;
    }
    if raw > f32::from(max) {
        return max;
    }
    raw as u16
}

/// Measures the monospace cell advance width for the terminal font on the active window.
pub fn measure_cell_width(window: &mut Window) -> Pixels {
    let font = terminal_font(false, false);
    let run = TextRun {
        len: 1,
        font,
        color: Hsla::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(
        SharedString::from("M"),
        px(TERMINAL_FONT_SIZE_PX),
        &[run],
        None,
    );
    let measured = f32::from(shaped.width);
    if measured.is_finite() && measured >= 1.0 {
        shaped.width
    } else {
        px(FALLBACK_CELL_WIDTH_PX)
    }
}

/// Resolved smart-copy payload captured once when the terminal right-click context menu opens.
///
/// Computing target, word, line, and OSC 133 output block on right-click avoids repeating
/// `libghostty-vt` FFI queries on every paint frame and keeps copy payloads stable while PTY output streams.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalContextMenuState {
    /// Window pixel coordinate where the user right-clicked.
    pub position: Point<Pixels>,
    /// Detected native OSC 8 hyperlink, text URL, or POSIX file path under the right-clicked cell.
    pub target: Option<SmartCopyTarget>,
    /// Non-blank word/token under the right-clicked cell.
    pub word: Option<String>,
    /// Full soft-wrapped logical line under the right-clicked cell.
    pub line: Option<String>,
    /// OSC 133 semantic command output block resolved for the right-click (or latest viewport output), or `None` when OSC 133 marks are absent.
    pub output_block: Option<String>,
}

/// Session-scoped terminal selection, pointer gesture, cached canvas geometry, and context-menu state.
///
/// Binding selection and pointer-gesture state to `SessionId` ensures switching, spawning, closing,
/// or dispatching Sessions automatically invalidates prior interactions without manual clears at every switch site.
pub struct TerminalSelectionState {
    canvas_bounds: Option<Bounds<Pixels>>,
    cell_width_px: f32,
    selection: Option<(SessionId, TerminalSelection)>,
    drag_anchor: Option<(SessionId, TerminalCellPoint)>,
    drag_mode: TerminalSelectionMode,
    context_menu: Option<(SessionId, TerminalContextMenuState)>,
    reported_button: Option<(SessionId, TerminalMouseButton)>,
    pending_click_cursor: Option<(SessionId, TerminalCellPoint)>,
}

impl TerminalSelectionState {
    /// Creates an empty selection state seeded with a fallback monospace cell width.
    pub const fn new(initial_cell_width_px: f32) -> Self {
        Self {
            canvas_bounds: None,
            cell_width_px: initial_cell_width_px,
            selection: None,
            drag_anchor: None,
            drag_mode: TerminalSelectionMode::Character,
            context_menu: None,
            reported_button: None,
            pending_click_cursor: None,
        }
    }

    /// Caches the latest painted terminal canvas bounds and measured monospace cell width.
    pub fn update_geometry(&mut self, bounds: Bounds<Pixels>, cell_width_px: f32) {
        self.canvas_bounds = Some(bounds);
        self.cell_width_px = cell_width_px;
    }

    /// Returns the active selection when it belongs to `active_session_id`.
    pub fn selection_for(&self, active_session_id: Option<SessionId>) -> Option<TerminalSelection> {
        let active_id = active_session_id?;
        self.selection
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, selection)| selection)
    }

    /// Returns the open right-click context menu state when it belongs to `active_session_id`.
    pub fn context_menu_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<&TerminalContextMenuState> {
        let active_id = active_session_id?;
        self.context_menu
            .as_ref()
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, menu)| menu)
    }

    /// Clears all selection, drag, pointer-gesture, and context-menu state. Returns `true` if any visible state cleared.
    pub fn clear(&mut self) -> bool {
        let had_visible = self.selection.is_some() || self.context_menu.is_some();
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        had_visible
    }

    /// Dismisses only the floating context menu, returning `true` if one was open.
    pub fn dismiss_context_menu(&mut self) -> bool {
        self.context_menu.take().is_some()
    }

    /// Ends any in-progress mouse drag or TUI button capture and dismisses the context menu (for example on window blur).
    pub fn end_interaction(&mut self) -> bool {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        self.dismiss_context_menu()
    }

    /// Ends any active local drag, pending zero-drag click, or TUI button capture without clearing finalized selection.
    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
    }

    /// Returns `true` while a local text-selection drag is in progress.
    pub const fn is_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    /// Returns `true` when `position` lies within the latest painted terminal canvas bounds.
    pub fn contains_point(&self, position: Point<Pixels>) -> bool {
        self.canvas_bounds
            .is_some_and(|bounds| bounds.contains(&position))
    }

    /// Resolves `TerminalMouseSurface`, surface-local pixel coordinates, and clamped cell coordinate for `position`.
    pub fn mouse_surface_and_position(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<(TerminalMouseSurface, f32, f32, TerminalCellPoint)> {
        let bounds = self.canvas_bounds?;
        let cell = self.hit_test(position, snapshot)?;
        let width_f32 = f32::from(bounds.size.width).max(0.0);
        let height_f32 = f32::from(bounds.size.height).max(0.0);
        let raw_x = f32::from(position.x) - f32::from(bounds.origin.x);
        let raw_y = f32::from(position.y) - f32::from(bounds.origin.y);
        let surface_x_px = if raw_x.is_finite() {
            raw_x.clamp(0.0, width_f32)
        } else {
            0.0
        };
        let surface_y_px = if raw_y.is_finite() {
            raw_y.clamp(0.0, height_f32)
        } else {
            0.0
        };
        let surface = TerminalMouseSurface {
            width_px: clamp_surface_pixel_u32(width_f32),
            height_px: clamp_surface_pixel_u32(height_f32),
            cell_width_px: clamp_surface_pixel_u32(self.cell_width_px),
            cell_height_px: clamp_surface_pixel_u32(TERMINAL_LINE_HEIGHT_PX),
            padding_px: TERMINAL_PADDING_PX as u32,
        };
        Some((surface, surface_x_px, surface_y_px, cell))
    }

    /// Records a mouse button press forwarded to a TUI app so drag and release stay paired across Shift changes.
    pub fn begin_reported_button(&mut self, session_id: SessionId, button: TerminalMouseButton) {
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = Some((session_id, button));
    }

    /// Returns the currently held TUI-reported button when it belongs to `active_session_id`.
    pub fn reported_button_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<TerminalMouseButton> {
        let active_id = active_session_id?;
        self.reported_button
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, button)| button)
    }

    /// Clears and returns `true` when `button` matches the active TUI-reported button for `active_session_id`.
    pub fn take_reported_button_if_matches(
        &mut self,
        active_session_id: Option<SessionId>,
        button: TerminalMouseButton,
    ) -> bool {
        let Some(active_id) = active_session_id else {
            self.reported_button = None;
            return false;
        };
        match self.reported_button {
            Some((session_id, reported)) if session_id == active_id && reported == button => {
                self.reported_button = None;
                true
            }
            Some((session_id, _)) if session_id != active_id => {
                self.reported_button = None;
                false
            }
            _ => false,
        }
    }

    /// Arms a plain zero-drag single click candidate at `cell` for click-to-position cursor on `mouse_up`.
    pub fn arm_click_to_cursor(&mut self, session_id: SessionId, cell: TerminalCellPoint) {
        self.pending_click_cursor = Some((session_id, cell));
    }

    /// Consumes the pending zero-drag click candidate on Left `mouse_up`, returning `Some(cell)` only if released inside the canvas on the same cell.
    pub fn take_click_to_cursor_target(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        snapshot: Option<&TerminalSnapshot>,
    ) -> Option<TerminalCellPoint> {
        self.drag_anchor = None;
        let (pending_session, down_cell) = self.pending_click_cursor.take()?;
        let active_id = active_session_id?;
        if active_id != pending_session
            || self.selection_for(Some(active_id)).is_some()
            || !self.contains_point(position)
        {
            return None;
        }
        let up_cell = self.hit_test(position, snapshot?)?;
        (up_cell == down_cell).then_some(down_cell)
    }

    /// Opens the right-click context menu for `session_id` with captured smart-copy context without clearing selection.
    pub fn open_context_menu(&mut self, session_id: SessionId, menu: TerminalContextMenuState) {
        self.drag_anchor = None;
        self.pending_click_cursor = None;
        self.context_menu = Some((session_id, menu));
    }

    /// Takes and dismisses the open right-click context menu state without cloning its payloads.
    pub fn take_context_menu(&mut self) -> Option<TerminalContextMenuState> {
        self.context_menu.take().map(|(_, menu)| menu)
    }

    /// Selects all visible rows in `snapshot` for `session_id` (`Cmd+A`).
    pub fn select_all(&mut self, session_id: SessionId, snapshot: &TerminalSnapshot) {
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.selection =
            TerminalSelection::select_all(snapshot).map(|selection| (session_id, selection));
    }

    /// Hit-tests window `position` against cached terminal canvas bounds and `snapshot` dimensions.
    pub fn hit_test(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<TerminalCellPoint> {
        let bounds = self.canvas_bounds?;
        hit_test_terminal_cell(
            f32::from(position.x),
            f32::from(position.y),
            TerminalGridGeometry {
                bounds_origin_x: f32::from(bounds.origin.x),
                bounds_origin_y: f32::from(bounds.origin.y),
                padding_px: TERMINAL_PADDING_PX,
                cell_width_px: self.cell_width_px,
                line_height_px: TERMINAL_LINE_HEIGHT_PX,
                cols: snapshot.cols,
                rows: snapshot.rows,
            },
        )
    }

    /// Handles left `mouse_down` on the terminal canvas (single click, double-click word, triple-click line, Shift+click).
    pub fn handle_left_mouse_down(
        &mut self,
        session_id: SessionId,
        cell: TerminalCellPoint,
        click_count: usize,
        shift: bool,
    ) {
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = None;
        if shift && let Some(existing) = self.selection_for(Some(session_id)) {
            self.selection = Some((session_id, existing.extend_to(cell)));
            self.drag_anchor = Some((session_id, existing.anchor));
            self.drag_mode = existing.mode;
            return;
        }

        match click_count {
            0 | 1 => {
                self.selection = None;
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Character;
            }
            2 => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Word;
                self.selection = Some((
                    session_id,
                    TerminalSelection::new(cell, cell, TerminalSelectionMode::Word),
                ));
            }
            _ => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Line;
                self.selection = Some((
                    session_id,
                    TerminalSelection::new(cell, cell, TerminalSelectionMode::Line),
                ));
            }
        }
    }

    /// Updates an active mouse drag and returns `true` only when the highlighted selection changed.
    pub fn handle_mouse_drag(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        is_dragging: bool,
        snapshot: Option<&TerminalSnapshot>,
    ) -> bool {
        let Some((drag_session_id, anchor)) = self.drag_anchor else {
            return false;
        };
        if !is_dragging || active_session_id != Some(drag_session_id) {
            self.drag_anchor = None;
            self.pending_click_cursor = None;
            return false;
        }
        let Some(snapshot) = snapshot else {
            return false;
        };
        let Some(cell) = self.hit_test(position, snapshot) else {
            return false;
        };

        let existing = self.selection_for(Some(drag_session_id));
        let next_selection = match self.drag_mode {
            TerminalSelectionMode::Character => {
                if cell != anchor || existing.is_some() {
                    self.pending_click_cursor = None;
                    Some((
                        drag_session_id,
                        TerminalSelection::new(anchor, cell, TerminalSelectionMode::Character),
                    ))
                } else {
                    None
                }
            }
            mode => {
                self.pending_click_cursor = None;
                Some((drag_session_id, TerminalSelection::new(anchor, cell, mode)))
            }
        };

        if next_selection != self.selection {
            self.selection = next_selection;
            true
        } else {
            false
        }
    }
}

/// Extracts non-empty copyable text for `Cmd+C` / right-click Copy from the active selection only.
///
/// Returns `None` when nothing is selected or the selected cells contain only whitespace,
/// matching standard macOS terminal behavior.
pub fn resolve_selected_copy_text(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<TerminalSelection>,
) -> Option<String> {
    let snapshot = snapshot?;
    let selection = selection?;
    let text = extract_selected_text(snapshot, &selection);
    if text.is_empty() { None } else { Some(text) }
}

/// Resolves copyable text for `Cmd+Shift+C`: prefers an active non-empty selection without querying
/// the terminal engine, falling back to `load_visible_text` when nothing is selected.
pub fn resolve_cmd_shift_c_copy_text<E>(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<TerminalSelection>,
    load_visible_text: impl FnOnce() -> Result<Option<String>, E>,
) -> Result<Option<String>, E> {
    if let Some(selected) = resolve_selected_copy_text(snapshot, selection) {
        return Ok(Some(selected));
    }
    Ok(load_visible_text()?.filter(|text| !text.is_empty()))
}

/// Resolves a safe browser-openable `http(s)://` URL under `cell` for `Cmd+Click`, preferring
/// native OSC 8 hyperlinks and blocking non-HTTP(S) schemes such as `file://` or `javascript:`.
pub fn resolve_cmd_click_open_url(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
    osc8_hyperlink: Option<&str>,
) -> Option<String> {
    match resolve_smart_copy_target(snapshot, cell, osc8_hyperlink) {
        Some(SmartCopyTarget::Url(url)) if is_safe_openable_url(&url) => Some(url),
        _ => None,
    }
}

/// Estimates the logical pixel height of a floating terminal context menu with `item_count` rows
/// and `separator_count` horizontal dividers for viewport edge clamping.
pub fn estimate_terminal_context_menu_height(item_count: usize, separator_count: usize) -> f32 {
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX
        + (item_count as f32) * TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX
        + (separator_count as f32) * TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX
}

/// Clamps a floating context menu origin with `menu_width` and `menu_height` inside the active window viewport (`RULE-027`).
pub fn clamp_menu_origin(
    click_x: f32,
    click_y: f32,
    menu_width: f32,
    menu_height: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let safe_width = if menu_width.is_finite() && menu_width > 0.0 {
        menu_width
    } else {
        TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX
    };
    let safe_height = if menu_height.is_finite() && menu_height > 0.0 {
        menu_height
    } else {
        TERMINAL_CONTEXT_MENU_HEIGHT_PX
    };
    let max_x = (viewport_width - safe_width - TERMINAL_CONTEXT_MENU_MARGIN_PX)
        .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
    let max_y = (viewport_height - safe_height - TERMINAL_CONTEXT_MENU_MARGIN_PX)
        .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
    let clamped_x = if click_x.is_finite() {
        click_x.clamp(TERMINAL_CONTEXT_MENU_MARGIN_PX, max_x)
    } else {
        TERMINAL_CONTEXT_MENU_MARGIN_PX
    };
    let clamped_y = if click_y.is_finite() {
        click_y.clamp(TERMINAL_CONTEXT_MENU_MARGIN_PX, max_y)
    } else {
        TERMINAL_CONTEXT_MENU_MARGIN_PX
    };
    (clamped_x, clamped_y)
}

/// Paints a `TerminalSnapshot` directly onto the GPUI Metal scene graph inside a strict clip mask.
pub fn paint_terminal_snapshot(
    bounds: Bounds<Pixels>,
    snapshot: &TerminalSnapshot,
    cell_width: Pixels,
    is_focused: bool,
    selection: Option<(TerminalSelection, TerminalSelectionColors)>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let default_bg = to_hsla(snapshot.palette.default_bg);
        let default_fg = to_hsla(snapshot.palette.default_fg);
        let cursor_color = snapshot.palette.cursor.map_or(default_fg, to_hsla);

        window.paint_quad(fill(bounds, default_bg));

        let metrics = GridRenderMetrics {
            origin_x: bounds.origin.x + px(TERMINAL_PADDING_PX),
            cell_width,
            line_height: px(TERMINAL_LINE_HEIGHT_PX),
            font_size: px(TERMINAL_FONT_SIZE_PX),
        };
        let origin_y = bounds.origin.y + px(TERMINAL_PADDING_PX);
        // Resolve selection bounds once per frame so Word/Line boundary scans never repeat per row.
        let resolved_selection = selection.and_then(|(active, colors)| {
            active
                .normalized_bounds(snapshot)
                .map(|bounds_pair| (bounds_pair, colors))
        });

        for (row_index, row) in snapshot.rows_data.iter().enumerate() {
            let row_y = origin_y + metrics.line_height * (row_index as f32);
            if row_y >= bounds.origin.y + bounds.size.height {
                break;
            }
            let row_selection = resolved_selection.and_then(|((start, end), colors)| {
                TerminalSelection::row_col_range_for_bounds(snapshot, start, end, row_index)
                    .map(|cols| (cols, colors))
            });
            paint_row_backgrounds(row, row_y, metrics, snapshot, row_selection, window);
            paint_row_text(row, row_y, metrics, snapshot, row_selection, window, cx);
        }

        if snapshot.cursor.visible
            && snapshot.cursor.row < snapshot.rows
            && snapshot.cursor.col < snapshot.cols
        {
            let cursor_origin = Point::new(
                metrics.origin_x + metrics.cell_width * f32::from(snapshot.cursor.col),
                origin_y + metrics.line_height * f32::from(snapshot.cursor.row),
            );
            let cursor_bounds = Bounds::new(
                cursor_origin,
                Size::new(metrics.cell_width, metrics.line_height),
            );
            if is_focused {
                let mut translucent_cursor = cursor_color;
                translucent_cursor.a = FOCUSED_CURSOR_OPACITY;
                window.paint_quad(fill(cursor_bounds, translucent_cursor));
            } else {
                window.paint_quad(outline(
                    cursor_bounds,
                    cursor_color,
                    gpui::BorderStyle::Solid,
                ));
            }
        }
    });
}

/// Coalesces adjacent cells sharing a resolved background or selection highlight color into minimal GPU quads.
fn paint_row_backgrounds(
    row: &TerminalRow,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    snapshot: &TerminalSnapshot,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    window: &mut Window,
) {
    let mut run_start_col: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;

    for (col_index, cell) in row.cells.iter().enumerate() {
        let selected_bg = row_selection.and_then(|((start, end), colors)| {
            (col_index >= start && col_index <= end).then_some(colors.background)
        });
        let resolved_bg = if let Some(bg) = selected_bg {
            Some(bg)
        } else if cell.style.inverse {
            Some(cell.style.fg.unwrap_or(snapshot.palette.default_fg))
        } else {
            cell.style.bg
        };

        if resolved_bg != run_bg {
            if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
                paint_bg_span(start, col_index, bg_rgb, row_y, metrics, window);
            }
            run_start_col = resolved_bg.map(|_| col_index);
            run_bg = resolved_bg;
        }
    }

    if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
        paint_bg_span(start, row.cells.len(), bg_rgb, row_y, metrics, window);
    }
}

/// Paints a solid background quad covering columns `start_col..end_col` on `row_y`.
fn paint_bg_span(
    start_col: usize,
    end_col: usize,
    bg_rgb: TerminalRgb,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    window: &mut Window,
) {
    // Clamp against accidental inverted bounds so we never paint a negative-width quad.
    let span_cols = end_col.saturating_sub(start_col);
    if span_cols == 0 {
        return;
    }
    let quad_bounds = Bounds::new(
        Point::new(
            metrics.origin_x + metrics.cell_width * (start_col as f32),
            row_y,
        ),
        Size::new(metrics.cell_width * (span_cols as f32), metrics.line_height),
    );
    window.paint_quad(fill(quad_bounds, to_hsla(bg_rgb)));
}

/// Shapes and paints a single terminal row's glyphs, isolating wide/complex clusters so monospace columns stay aligned.
fn paint_row_text(
    row: &TerminalRow,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    snapshot: &TerminalSnapshot,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut segment_start_col: Option<usize> = None;
    let mut segment_text = String::new();
    let mut segment_runs: Vec<TextRun> = Vec::new();
    let mut current_key: Option<TextRunStyleKey> = None;
    let mut segment_has_underline = false;

    for (col_index, cell) in row.cells.iter().enumerate() {
        if cell.display_width == 0 {
            continue;
        }

        let selected_fg = row_selection.and_then(|((start, end), colors)| {
            (col_index >= start && col_index <= end).then_some(colors.foreground)
        });
        let fg = if let Some(fg) = selected_fg {
            fg
        } else if cell.style.inverse {
            cell.style.bg.unwrap_or(snapshot.palette.default_bg)
        } else {
            cell.style.fg.unwrap_or(snapshot.palette.default_fg)
        };
        let key = TextRunStyleKey {
            fg,
            bold: cell.style.bold,
            italic: cell.style.italic,
            underline: cell.style.underline,
        };
        let glyph = if cell.style.invisible || cell.text.is_empty() {
            " "
        } else {
            cell.text.as_str()
        };

        // Paint wide CJK/emoji cells or multi-scalar grapheme clusters individually at their exact
        // column x-offset so GPUI's monospace `force_width` never shifts subsequent columns left.
        let is_complex_cell = cell.display_width > 1 || glyph.chars().count() > 1;
        if is_complex_cell {
            flush_narrow_segment(
                &mut segment_start_col,
                &mut segment_text,
                &mut segment_runs,
                &mut current_key,
                &mut segment_has_underline,
                row_y,
                metrics,
                window,
                cx,
            );
            let run = make_text_run(glyph.len(), key);
            let shaped = window.text_system().shape_line(
                SharedString::from(glyph.to_string()),
                metrics.font_size,
                &[run],
                None,
            );
            let origin = Point::new(
                metrics.origin_x + metrics.cell_width * (col_index as f32),
                row_y,
            );
            if let Err(err) = shaped.paint(origin, metrics.line_height, window, cx) {
                eprintln!("code-buddy failed to paint wide terminal cell: {err}");
            }
            continue;
        }

        if segment_start_col.is_none() {
            segment_start_col = Some(col_index);
        }
        segment_text.push_str(glyph);
        if key.underline {
            segment_has_underline = true;
        }
        if current_key == Some(key)
            && let Some(last_run) = segment_runs.last_mut()
        {
            last_run.len += glyph.len();
        } else {
            segment_runs.push(make_text_run(glyph.len(), key));
            current_key = Some(key);
        }
    }

    flush_narrow_segment(
        &mut segment_start_col,
        &mut segment_text,
        &mut segment_runs,
        &mut current_key,
        &mut segment_has_underline,
        row_y,
        metrics,
        window,
        cx,
    );
}

/// Shapes and paints the accumulated narrow-cell text buffer at its starting column, then resets scratch buffers.
#[allow(clippy::too_many_arguments)]
fn flush_narrow_segment(
    segment_start_col: &mut Option<usize>,
    segment_text: &mut String,
    segment_runs: &mut Vec<TextRun>,
    current_key: &mut Option<TextRunStyleKey>,
    segment_has_underline: &mut bool,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(start_col) = segment_start_col.take()
        && (!segment_text.trim().is_empty() || *segment_has_underline)
    {
        let text = std::mem::take(segment_text);
        let shaped = window.text_system().shape_line(
            SharedString::from(text),
            metrics.font_size,
            segment_runs,
            Some(metrics.cell_width),
        );
        let origin = Point::new(
            metrics.origin_x + metrics.cell_width * (start_col as f32),
            row_y,
        );
        if let Err(err) = shaped.paint(origin, metrics.line_height, window, cx) {
            eprintln!("code-buddy failed to paint terminal row: {err}");
        }
    }
    segment_text.clear();
    segment_runs.clear();
    *current_key = None;
    *segment_has_underline = false;
}

/// Builds a GPUI `TextRun` of `byte_len` bytes from a resolved `TextRunStyleKey`.
fn make_text_run(byte_len: usize, key: TextRunStyleKey) -> TextRun {
    let color = to_hsla(key.fg);
    let underline = key.underline.then(|| UnderlineStyle {
        color: Some(color),
        thickness: px(UNDERLINE_THICKNESS_PX),
        wavy: false,
    });
    TextRun {
        len: byte_len,
        font: terminal_font(key.bold, key.italic),
        color,
        background_color: None,
        underline,
        strikethrough: None,
    }
}

/// Constructs the monospace terminal `Font` for the requested bold/italic flags.
fn terminal_font(bold: bool, italic: bool) -> Font {
    Font {
        family: SharedString::from(TERMINAL_FONT_FAMILY),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// Clamps a positive logical pixel dimension into `[1, MAX_MOUSE_SURFACE_DIMENSION_PX]`.
fn clamp_surface_pixel_u32(raw: f32) -> u32 {
    if !raw.is_finite() || raw <= 1.0 {
        return 1;
    }
    raw.round().clamp(1.0, MAX_MOUSE_SURFACE_DIMENSION_PX) as u32
}

/// Converts a core `TerminalRgb` into GPUI `Hsla`.
fn to_hsla(color: TerminalRgb) -> Hsla {
    rgb(color.to_u32()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_terminal_size_clamps_both_lower_and_upper_bounds() {
        let tiny = compute_terminal_size_from_pixels(0.0, 0.0, 8.0, 16.0);
        assert_eq!(tiny.cols(), 1);
        assert_eq!(tiny.rows(), 1);

        let nan_bounds = compute_terminal_size_from_pixels(f32::NAN, -50.0, 0.0, -4.0);
        assert_eq!(nan_bounds.cols(), 1);
        assert_eq!(nan_bounds.rows(), 1);

        let huge = compute_terminal_size_from_pixels(100_000.0, 100_000.0, 8.0, 16.0);
        assert_eq!(huge.cols(), MAX_TERMINAL_COLS);
        assert_eq!(huge.rows(), MAX_TERMINAL_ROWS);

        let standard = compute_terminal_size_from_pixels(820.0, 500.0, 8.0, 16.0);
        assert_eq!(standard.cols(), 100);
        assert_eq!(standard.rows(), 30);
        assert_eq!(standard.cell_width_px(), 8);
        assert_eq!(standard.cell_height_px(), 16);
    }

    fn sample_snapshot() -> TerminalSnapshot {
        use code_buddy_core::{TerminalCell, TerminalCellStyle, TerminalCursor, TerminalPalette};
        let make_row = |text: &str, wrapped: bool| {
            let mut cells: Vec<TerminalCell> = text
                .chars()
                .map(|ch| {
                    if ch == ' ' {
                        TerminalCell::blank()
                    } else {
                        TerminalCell {
                            text: ch.to_string(),
                            style: TerminalCellStyle::default(),
                            display_width: 1,
                            ..TerminalCell::blank()
                        }
                    }
                })
                .collect();
            while cells.len() < 12 {
                cells.push(TerminalCell::blank());
            }
            TerminalRow { cells, wrapped }
        };
        TerminalSnapshot {
            cols: 12,
            rows: 3,
            rows_data: vec![
                make_row("hello world", false),
                make_row("second line", false),
                make_row("", false),
            ],
            cursor: TerminalCursor {
                col: 0,
                row: 0,
                visible: true,
            },
            palette: TerminalPalette::default(),
        }
    }

    #[test]
    fn cmd_c_copies_only_active_selection_and_cmd_a_selects_full_viewport() {
        let snapshot = sample_snapshot();

        assert_eq!(resolve_selected_copy_text(Some(&snapshot), None), None);

        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), Some(blank_sel)),
            None
        );

        let select_all = TerminalSelection::select_all(&snapshot);
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), select_all).as_deref(),
            Some("hello world\nsecond line")
        );
    }

    #[test]
    fn selection_state_auto_invalidates_across_session_switches() {
        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);

        state.select_all(session_a, &snapshot);
        state.open_context_menu(
            session_a,
            TerminalContextMenuState {
                position: Point::new(px(40.0), px(40.0)),
                target: None,
                word: Some("hello".to_string()),
                line: Some("hello world".to_string()),
                output_block: None,
            },
        );
        assert!(state.selection_for(Some(session_a)).is_some());
        assert!(state.context_menu_for(Some(session_a)).is_some());

        assert_eq!(state.selection_for(Some(session_b)), None);
        assert_eq!(state.context_menu_for(Some(session_b)), None);
        assert_eq!(state.selection_for(None), None);
    }

    #[test]
    fn clamp_context_menu_origin_keeps_menu_inside_window_bounds() {
        let width = crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX;
        let (x, y) = clamp_menu_origin(
            1300.0,
            840.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x, 1360.0 - width - TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(
            y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );

        let (nan_x, nan_y) = clamp_menu_origin(
            f32::NAN,
            -20.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            800.0,
            600.0,
        );
        assert_eq!(nan_x, TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(nan_y, TERMINAL_CONTEXT_MENU_MARGIN_PX);
    }

    #[test]
    fn clamp_menu_origin_respects_custom_menu_height_for_sidebar_context_menu() {
        let max_y =
            860.0 - crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX;
        let (x_at_boundary, y_at_boundary) = clamp_menu_origin(
            240.0,
            max_y,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_at_boundary, 240.0);
        assert_eq!(y_at_boundary, max_y);

        let (x_past_boundary, y_past_boundary) = clamp_menu_origin(
            240.0,
            max_y + 1.0,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_past_boundary, 240.0);
        assert_eq!(y_past_boundary, max_y);
    }

    #[test]
    fn mouse_gesture_state_distinguishes_zero_drag_click_from_drag_and_tracks_reported_buttons() {
        use code_buddy_core::TerminalMouseButton;

        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(80.0)),
        );
        state.update_geometry(bounds, 8.0);

        let cell_2_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 18.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        let cell_4_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 34.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        assert!(state.contains_point(cell_2_0_pos));
        assert!(!state.contains_point(Point::new(px(20.0), px(20.0))));

        let surface_hit = state.mouse_surface_and_position(cell_2_0_pos, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, sx, sy, cell)) = surface_hit {
            assert_eq!(surface.width_px, 120);
            assert_eq!(surface.height_px, 80);
            assert_eq!(surface.padding_px, TERMINAL_PADDING_PX as u32);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 0 });
            assert!((sx - 28.0).abs() < 0.01);
            assert!((sy - 14.0).abs() < 0.01);
        }

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 2, row: 0 }, 1, false);
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            Some(TerminalCellPoint { col: 2, row: 0 })
        );

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 2, row: 0 }, 1, false);
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert!(state.handle_mouse_drag(Some(session_a), cell_4_0_pos, true, Some(&snapshot)));
        assert!(state.handle_mouse_drag(Some(session_a), cell_2_0_pos, true, Some(&snapshot)));
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            None
        );

        state.begin_reported_button(session_a, TerminalMouseButton::Right);
        assert_eq!(
            state.reported_button_for(Some(session_a)),
            Some(TerminalMouseButton::Right)
        );
        assert_eq!(state.reported_button_for(Some(session_b)), None);
        assert!(!state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Left));
        assert!(state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Right));
        assert_eq!(state.reported_button_for(Some(session_a)), None);

        let origin_cell = TerminalCellPoint { col: 0, row: 0 };
        state.handle_left_mouse_down(session_a, origin_cell, 1, false);
        state.arm_click_to_cursor(session_a, origin_cell);
        assert_eq!(
            state.take_click_to_cursor_target(
                Some(session_a),
                Point::new(px(10.0), px(10.0)),
                Some(&snapshot)
            ),
            None
        );

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 0, row: 0 }, 2, false);
        assert!(state.selection_for(Some(session_a)).is_some());
        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 6, row: 0 }, 2, false);
        assert_eq!(
            state.selection_for(Some(session_a)),
            Some(TerminalSelection::new(
                TerminalCellPoint { col: 6, row: 0 },
                TerminalCellPoint { col: 6, row: 0 },
                TerminalSelectionMode::Word,
            ))
        );
    }

    #[test]
    fn dynamic_context_menu_height_and_clamping_fit_variable_item_counts_inside_viewport() {
        let min_height = estimate_terminal_context_menu_height(3, 1);
        let full_height = estimate_terminal_context_menu_height(8, 1);
        assert!(full_height > min_height);

        let (x, y) = clamp_menu_origin(
            1350.0,
            850.0,
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            full_height,
            1360.0,
            860.0,
        );
        assert_eq!(
            x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(y, 860.0 - full_height - TERMINAL_CONTEXT_MENU_MARGIN_PX);

        let (fallback_x, fallback_y) =
            clamp_menu_origin(1350.0, 850.0, f32::NAN, -5.0, 1360.0, 860.0);
        assert_eq!(
            fallback_x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(
            fallback_y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
    }

    #[test]
    fn cmd_shift_c_and_cmd_click_helpers_enforce_selection_fallback_and_safe_url_policy() {
        let snapshot = sample_snapshot();
        let word_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 0 },
            TerminalCellPoint { col: 4, row: 0 },
            TerminalSelectionMode::Character,
        );
        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );

        let mut loaded_when_selected = false;
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), Some(word_sel), || {
                loaded_when_selected = true;
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("hello".to_string()))
        );
        assert!(!loaded_when_selected);

        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), Some(blank_sel), || {
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || {
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || Ok(
                Some(String::new())
            )),
            Ok(None)
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || Err("vt error")),
            Err("vt error")
        );

        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("https://example.com/osc8")
            )
            .as_deref(),
            Some("https://example.com/osc8")
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("file:///System/Applications/Calculator.app")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("javascript:alert(1)")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(&snapshot, TerminalCellPoint { col: 1, row: 0 }, None),
            None
        );
    }
}
