use code_buddy_core::{TerminalRgb, TerminalRow, TerminalSize, TerminalSnapshot};
use gpui::{
    App, Bounds, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Point, SharedString,
    Size, TextRun, UnderlineStyle, Window, fill, outline, px, rgb,
};

/// Default monospace font family on macOS for terminal cells.
pub const TERMINAL_FONT_FAMILY: &str = "Menlo";
/// Terminal font size in logical pixels.
pub const TERMINAL_FONT_SIZE_PX: f32 = 13.0;
/// Terminal line height in logical pixels.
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

/// Converts logical panel bounds and measured font cell geometry into a validated `TerminalSize`.
pub fn compute_terminal_size_from_pixels(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
) -> TerminalSize {
    let safe_cell_w = if cell_width_px.is_finite() && cell_width_px >= 1.0 {
        cell_width_px
    } else {
        FALLBACK_CELL_WIDTH_PX
    };
    let safe_cell_h = if line_height_px.is_finite() && line_height_px >= 1.0 {
        line_height_px
    } else {
        TERMINAL_LINE_HEIGHT_PX
    };

    let usable_w = (width_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);
    let usable_h = (height_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);

    let cols = clamp_dimension(
        (usable_w / safe_cell_w).floor(),
        MIN_TERMINAL_COLS,
        MAX_TERMINAL_COLS,
    );
    let rows = clamp_dimension(
        (usable_h / safe_cell_h).floor(),
        MIN_TERMINAL_ROWS,
        MAX_TERMINAL_ROWS,
    );

    let cell_w_u32 = safe_cell_w.round().clamp(1.0, 256.0) as u32;
    let cell_h_u32 = safe_cell_h.round().clamp(1.0, 256.0) as u32;

    // cols and rows are guaranteed >= 1 by clamp_dimension above.
    TerminalSize {
        cols,
        rows,
        cell_width_px: cell_w_u32,
        cell_height_px: cell_h_u32,
    }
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

/// Paints a `TerminalSnapshot` directly onto the GPUI Metal scene graph.
pub fn paint_terminal_snapshot(
    bounds: Bounds<Pixels>,
    snapshot: &TerminalSnapshot,
    cell_width: Pixels,
    is_focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let default_bg = to_hsla(snapshot.palette.default_bg);
    let default_fg = to_hsla(snapshot.palette.default_fg);
    let cursor_color = snapshot.palette.cursor.map_or(default_fg, to_hsla);

    window.paint_quad(fill(bounds, default_bg));

    let origin_x = bounds.origin.x + px(TERMINAL_PADDING_PX);
    let origin_y = bounds.origin.y + px(TERMINAL_PADDING_PX);
    let line_height = px(TERMINAL_LINE_HEIGHT_PX);
    let font_size = px(TERMINAL_FONT_SIZE_PX);

    for (row_index, row) in snapshot.rows_data.iter().enumerate() {
        let row_y = origin_y + line_height * (row_index as f32);
        if row_y >= bounds.origin.y + bounds.size.height {
            break;
        }
        paint_row_backgrounds(
            row,
            origin_x,
            row_y,
            cell_width,
            line_height,
            snapshot,
            window,
        );
        paint_row_text(
            row,
            origin_x,
            row_y,
            cell_width,
            line_height,
            font_size,
            snapshot,
            window,
            cx,
        );
    }

    if snapshot.cursor.visible
        && snapshot.cursor.row < snapshot.rows
        && snapshot.cursor.col < snapshot.cols
    {
        let cursor_origin = Point::new(
            origin_x + cell_width * f32::from(snapshot.cursor.col),
            origin_y + line_height * f32::from(snapshot.cursor.row),
        );
        let cursor_bounds = Bounds::new(cursor_origin, Size::new(cell_width, line_height));
        if is_focused {
            let mut translucent_cursor = cursor_color;
            translucent_cursor.a = 0.65;
            window.paint_quad(fill(cursor_bounds, translucent_cursor));
        } else {
            window.paint_quad(outline(
                cursor_bounds,
                cursor_color,
                gpui::BorderStyle::Solid,
            ));
        }
    }
}

fn paint_row_backgrounds(
    row: &TerminalRow,
    origin_x: Pixels,
    row_y: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
    snapshot: &TerminalSnapshot,
    window: &mut Window,
) {
    let mut run_start_col: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;

    for (col_index, cell) in row.cells.iter().enumerate() {
        let resolved_bg = if cell.style.inverse {
            Some(cell.style.fg.unwrap_or(snapshot.palette.default_fg))
        } else {
            cell.style.bg
        };

        if resolved_bg != run_bg {
            if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
                paint_bg_span(
                    start,
                    col_index,
                    bg_rgb,
                    origin_x,
                    row_y,
                    cell_width,
                    line_height,
                    window,
                );
            }
            run_start_col = resolved_bg.map(|_| col_index);
            run_bg = resolved_bg;
        }
    }

    if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
        paint_bg_span(
            start,
            row.cells.len(),
            bg_rgb,
            origin_x,
            row_y,
            cell_width,
            line_height,
            window,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_span(
    start_col: usize,
    end_col: usize,
    bg_rgb: TerminalRgb,
    origin_x: Pixels,
    row_y: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
    window: &mut Window,
) {
    let span_cols = end_col.saturating_sub(start_col);
    if span_cols == 0 {
        return;
    }
    let quad_bounds = Bounds::new(
        Point::new(origin_x + cell_width * (start_col as f32), row_y),
        Size::new(cell_width * (span_cols as f32), line_height),
    );
    window.paint_quad(fill(quad_bounds, to_hsla(bg_rgb)));
}

#[allow(clippy::too_many_arguments)]
fn paint_row_text(
    row: &TerminalRow,
    origin_x: Pixels,
    row_y: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
    snapshot: &TerminalSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct RunKey {
        fg: TerminalRgb,
        bold: bool,
        italic: bool,
        underline: bool,
    }

    let mut row_text = String::with_capacity(row.cells.len());
    let mut runs: Vec<TextRun> = Vec::new();
    let mut current_key: Option<RunKey> = None;

    for cell in &row.cells {
        if cell.wide_continuation {
            continue;
        }

        let fg = if cell.style.inverse {
            cell.style.bg.unwrap_or(snapshot.palette.default_bg)
        } else {
            cell.style.fg.unwrap_or(snapshot.palette.default_fg)
        };
        let key = RunKey {
            fg,
            bold: cell.style.bold,
            italic: cell.style.italic,
            underline: cell.style.underline,
        };
        let glyph = if cell.text.is_empty() {
            " "
        } else {
            cell.text.as_str()
        };
        let byte_len = glyph.len();
        row_text.push_str(glyph);

        if current_key == Some(key)
            && let Some(last_run) = runs.last_mut()
        {
            last_run.len += byte_len;
        } else {
            let color = to_hsla(key.fg);
            let underline = key.underline.then(|| UnderlineStyle {
                color: Some(color),
                thickness: px(1.0),
                wavy: false,
            });
            runs.push(TextRun {
                len: byte_len,
                font: terminal_font(key.bold, key.italic),
                color,
                background_color: None,
                underline,
                strikethrough: None,
            });
            current_key = Some(key);
        }
    }

    if row_text.trim().is_empty() {
        return;
    }

    let shaped = window.text_system().shape_line(
        SharedString::from(row_text),
        font_size,
        &runs,
        Some(cell_width),
    );
    let _ = shaped.paint(Point::new(origin_x, row_y), line_height, window, cx);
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
    fn compute_terminal_size_clamps_small_and_invalid_bounds_and_floors_normal_bounds() {
        let tiny = compute_terminal_size_from_pixels(0.0, 0.0, 8.0, 16.0);
        assert_eq!(tiny.cols, 1);
        assert_eq!(tiny.rows, 1);

        let nan_bounds = compute_terminal_size_from_pixels(f32::NAN, -50.0, 0.0, -4.0);
        assert_eq!(nan_bounds.cols, 1);
        assert_eq!(nan_bounds.rows, 1);

        // Usable width = 820 - 20 = 800 -> 100 cols; usable height = 500 - 20 = 480 -> 30 rows.
        let standard = compute_terminal_size_from_pixels(820.0, 500.0, 8.0, 16.0);
        assert_eq!(standard.cols, 100);
        assert_eq!(standard.rows, 30);
        assert_eq!(standard.cell_width_px, 8);
        assert_eq!(standard.cell_height_px, 16);
    }
}
