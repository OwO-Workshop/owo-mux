use code_buddy_core::{
    SessionId, TerminalCellPoint, TerminalGridGeometry, TerminalRgb, TerminalRow,
    TerminalSelection, TerminalSelectionMode, TerminalSize, TerminalSnapshot,
    extract_selected_text, hit_test_terminal_cell,
};
use gpui::{
    App, Bounds, ContentMask, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Point,
    SharedString, Size, TextRun, UnderlineStyle, Window, fill, outline, px, rgb,
};

use crate::theme::{
    TERMINAL_CONTEXT_MENU_HEIGHT_PX, TERMINAL_CONTEXT_MENU_MARGIN_PX,
    TERMINAL_CONTEXT_MENU_WIDTH_PX, TerminalSelectionColors,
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

/// Session-scoped terminal selection, drag-anchor, cached canvas geometry, and context-menu state.
///
/// Binding selection state to `SessionId` ensures switching, spawning, closing, or dispatching
/// Sessions automatically invalidates prior selections without manual clears at every switch site.
pub struct TerminalSelectionState {
    canvas_bounds: Option<Bounds<Pixels>>,
    cell_width_px: f32,
    selection: Option<(SessionId, TerminalSelection)>,
    drag_anchor: Option<(SessionId, TerminalCellPoint)>,
    drag_mode: TerminalSelectionMode,
    context_menu: Option<(SessionId, Point<Pixels>)>,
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

    /// Returns the open right-click context menu anchor when it belongs to `active_session_id`.
    pub fn context_menu_for(&self, active_session_id: Option<SessionId>) -> Option<Point<Pixels>> {
        let active_id = active_session_id?;
        self.context_menu
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, position)| position)
    }

    /// Clears all selection, drag, and context-menu state. Returns `true` if any visible state cleared.
    pub fn clear(&mut self) -> bool {
        let had_visible = self.selection.is_some() || self.context_menu.is_some();
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        had_visible
    }

    /// Dismisses only the floating context menu, returning `true` if one was open.
    pub fn dismiss_context_menu(&mut self) -> bool {
        self.context_menu.take().is_some()
    }

    /// Ends any in-progress mouse drag and dismisses the context menu (for example on window blur).
    pub fn end_interaction(&mut self) -> bool {
        self.drag_anchor = None;
        self.dismiss_context_menu()
    }

    /// Ends an active mouse drag without clearing the finalized selection.
    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
    }

    /// Opens the right-click context menu for `session_id` at `position` without clearing selection.
    pub fn open_context_menu(&mut self, session_id: SessionId, position: Point<Pixels>) {
        self.drag_anchor = None;
        self.context_menu = Some((session_id, position));
    }

    /// Selects all visible rows in `snapshot` for `session_id` (`Cmd+A`).
    pub fn select_all(&mut self, session_id: SessionId, snapshot: &TerminalSnapshot) {
        self.drag_anchor = None;
        self.context_menu = None;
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
                    Some((
                        drag_session_id,
                        TerminalSelection::new(anchor, cell, TerminalSelectionMode::Character),
                    ))
                } else {
                    None
                }
            }
            mode => Some((drag_session_id, TerminalSelection::new(anchor, cell, mode))),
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

/// Clamps a floating context menu origin with `menu_width` and `menu_height` inside the active window viewport (`RULE-027`).
pub fn clamp_menu_origin(
    click_x: f32,
    click_y: f32,
    menu_width: f32,
    menu_height: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let max_x = (viewport_width - menu_width - TERMINAL_CONTEXT_MENU_MARGIN_PX)
        .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
    let max_y = (viewport_height - menu_height - TERMINAL_CONTEXT_MENU_MARGIN_PX)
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

/// Clamps the right-click terminal context menu origin inside the active window viewport.
pub fn clamp_context_menu_origin(
    click_x: f32,
    click_y: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    clamp_menu_origin(
        click_x,
        click_y,
        TERMINAL_CONTEXT_MENU_WIDTH_PX,
        TERMINAL_CONTEXT_MENU_HEIGHT_PX,
        viewport_width,
        viewport_height,
    )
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
        state.open_context_menu(session_a, Point::new(px(40.0), px(40.0)));
        assert!(state.selection_for(Some(session_a)).is_some());
        assert!(state.context_menu_for(Some(session_a)).is_some());

        assert_eq!(state.selection_for(Some(session_b)), None);
        assert_eq!(state.context_menu_for(Some(session_b)), None);
        assert_eq!(state.selection_for(None), None);
    }

    #[test]
    fn clamp_context_menu_origin_keeps_menu_inside_window_bounds() {
        let (x, y) = clamp_context_menu_origin(1300.0, 840.0, 1360.0, 860.0);
        assert_eq!(
            x,
            1360.0 - TERMINAL_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(
            y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );

        let (nan_x, nan_y) = clamp_context_menu_origin(f32::NAN, -20.0, 800.0, 600.0);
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
            TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_at_boundary, 240.0);
        assert_eq!(y_at_boundary, max_y);

        let (x_past_boundary, y_past_boundary) = clamp_menu_origin(
            240.0,
            max_y + 1.0,
            TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_past_boundary, 240.0);
        assert_eq!(y_past_boundary, max_y);
    }
}
