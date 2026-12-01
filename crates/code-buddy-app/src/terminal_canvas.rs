use code_buddy_core::{
    TerminalRgb, TerminalRow, TerminalSelection, TerminalSize, TerminalSnapshot,
};
use gpui::{
    App, Bounds, ContentMask, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Point,
    SharedString, Size, TextRun, UnderlineStyle, Window, fill, outline, px, rgb,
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

#[derive(Clone, Copy)]
struct GridRenderMetrics {
    origin_x: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextRunStyleKey {
    fg: TerminalRgb,
    bold: bool,
    italic: bool,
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

/// Paints a `TerminalSnapshot` directly onto the GPUI Metal scene graph inside a strict clip mask.
#[allow(clippy::too_many_arguments)]
pub fn paint_terminal_snapshot(
    bounds: Bounds<Pixels>,
    snapshot: &TerminalSnapshot,
    cell_width: Pixels,
    is_focused: bool,
    selection: Option<&TerminalSelection>,
    selection_colors: (TerminalRgb, TerminalRgb),
    window: &mut Window,
    cx: &mut App,
) {
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let default_bg = to_hsla(snapshot.palette.default_bg);
        let default_fg = to_hsla(snapshot.palette.default_fg);
        let cursor_color = snapshot.palette.cursor.map_or(default_fg, to_hsla);
        let (selection_bg, selection_fg) = selection_colors;

        window.paint_quad(fill(bounds, default_bg));

        let metrics = GridRenderMetrics {
            origin_x: bounds.origin.x + px(TERMINAL_PADDING_PX),
            cell_width,
            line_height: px(TERMINAL_LINE_HEIGHT_PX),
            font_size: px(TERMINAL_FONT_SIZE_PX),
        };
        let origin_y = bounds.origin.y + px(TERMINAL_PADDING_PX);

        for (row_index, row) in snapshot.rows_data.iter().enumerate() {
            let row_y = origin_y + metrics.line_height * (row_index as f32);
            if row_y >= bounds.origin.y + bounds.size.height {
                break;
            }
            let selected_cols = selection.and_then(|sel| sel.row_col_range(snapshot, row_index));
            paint_row_backgrounds(
                row,
                row_y,
                metrics,
                snapshot,
                selected_cols,
                selection_bg,
                window,
            );
            paint_row_text(
                row,
                row_y,
                metrics,
                snapshot,
                selected_cols,
                selection_fg,
                window,
                cx,
            );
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

fn paint_row_backgrounds(
    row: &TerminalRow,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    snapshot: &TerminalSnapshot,
    selected_cols: Option<(usize, usize)>,
    selection_bg: TerminalRgb,
    window: &mut Window,
) {
    let mut run_start_col: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;

    for (col_index, cell) in row.cells.iter().enumerate() {
        let is_selected =
            selected_cols.is_some_and(|(start, end)| col_index >= start && col_index <= end);
        let resolved_bg = if is_selected {
            Some(selection_bg)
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

#[allow(clippy::too_many_arguments)]
fn paint_row_text(
    row: &TerminalRow,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    snapshot: &TerminalSnapshot,
    selected_cols: Option<(usize, usize)>,
    selection_fg: TerminalRgb,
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

        let is_selected =
            selected_cols.is_some_and(|(start, end)| col_index >= start && col_index <= end);
        let fg = if is_selected {
            selection_fg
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

        // Usable width = 820 - 20 = 800 -> 100 cols; usable height = 500 - 20 = 480 -> 30 rows.
        let standard = compute_terminal_size_from_pixels(820.0, 500.0, 8.0, 16.0);
        assert_eq!(standard.cols(), 100);
        assert_eq!(standard.rows(), 30);
        assert_eq!(standard.cell_width_px(), 8);
        assert_eq!(standard.cell_height_px(), 16);
    }
}
