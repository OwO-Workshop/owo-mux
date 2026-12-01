use std::cmp::Ordering;

use crate::terminal::{TerminalCell, TerminalSnapshot};

/// 0-based cell coordinate inside the active terminal viewport.
///
/// Ordered in reading order (`row` first, then `col`) so selection ranges normalize cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalCellPoint {
    pub col: u16,
    pub row: u16,
}

impl Ord for TerminalCellPoint {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.row, self.col).cmp(&(other.row, other.col))
    }
}

impl PartialOrd for TerminalCellPoint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Granularity of an active terminal text selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalSelectionMode {
    #[default]
    Character,
    Word,
    Line,
}

/// Active terminal text selection represented by its anchor cell, focus cell, and granularity mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TerminalCellPoint,
    pub focus: TerminalCellPoint,
    pub mode: TerminalSelectionMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellWordClass {
    Whitespace,
    Word,
    Delimiter,
}

impl TerminalSelection {
    /// Creates a new selection spanning from `anchor` to `focus` at `mode` granularity.
    pub const fn new(
        anchor: TerminalCellPoint,
        focus: TerminalCellPoint,
        mode: TerminalSelectionMode,
    ) -> Self {
        Self {
            anchor,
            focus,
            mode,
        }
    }

    /// Returns a copy of this selection with its moving `focus` extended to `point` (Shift+click or drag).
    pub const fn extend_to(self, point: TerminalCellPoint) -> Self {
        Self {
            anchor: self.anchor,
            focus: point,
            mode: self.mode,
        }
    }

    /// Selects every visible cell in `snapshot` (`Cmd+A`), or `None` if the snapshot is empty.
    pub fn select_all(snapshot: &TerminalSnapshot) -> Option<Self> {
        let last_row = snapshot.rows_data.len().checked_sub(1)?;
        let last_col = snapshot
            .rows_data
            .get(last_row)?
            .cells
            .len()
            .checked_sub(1)?;
        let last_row_u16 = u16::try_from(last_row).ok()?;
        let last_col_u16 = u16::try_from(last_col).ok()?;
        Some(Self::new(
            TerminalCellPoint { col: 0, row: 0 },
            TerminalCellPoint {
                col: last_col_u16,
                row: last_row_u16,
            },
            TerminalSelectionMode::Character,
        ))
    }

    /// Resolves normalized, viewport-clamped inclusive `(start, end)` bounds for this selection.
    pub fn normalized_bounds(
        &self,
        snapshot: &TerminalSnapshot,
    ) -> Option<(TerminalCellPoint, TerminalCellPoint)> {
        let clamped_anchor = clamp_point(snapshot, self.anchor)?;
        let clamped_focus = clamp_point(snapshot, self.focus)?;

        match self.mode {
            TerminalSelectionMode::Character => {
                if clamped_anchor <= clamped_focus {
                    Some((clamped_anchor, clamped_focus))
                } else {
                    Some((clamped_focus, clamped_anchor))
                }
            }
            TerminalSelectionMode::Word => {
                let (anchor_start, anchor_end) = expand_word_bounds(snapshot, clamped_anchor)?;
                let (focus_start, focus_end) = expand_word_bounds(snapshot, clamped_focus)?;
                Some((anchor_start.min(focus_start), anchor_end.max(focus_end)))
            }
            TerminalSelectionMode::Line => {
                let first_row = usize::from(clamped_anchor.row.min(clamped_focus.row));
                let last_row = usize::from(clamped_anchor.row.max(clamped_focus.row));
                let (top_row, _) = logical_line_row_bounds(snapshot, first_row);
                let (_, bottom_row) = logical_line_row_bounds(snapshot, last_row);
                let bottom_last_col = snapshot
                    .rows_data
                    .get(bottom_row)?
                    .cells
                    .len()
                    .checked_sub(1)?;
                Some((
                    TerminalCellPoint {
                        col: 0,
                        row: u16::try_from(top_row).ok()?,
                    },
                    TerminalCellPoint {
                        col: u16::try_from(bottom_last_col).ok()?,
                        row: u16::try_from(bottom_row).ok()?,
                    },
                ))
            }
        }
    }

    /// Returns the inclusive `(start_col, end_col)` cell span highlighted on `row_index`, snapped around wide glyphs.
    pub fn row_col_range(
        &self,
        snapshot: &TerminalSnapshot,
        row_index: usize,
    ) -> Option<(usize, usize)> {
        let (start, end) = self.normalized_bounds(snapshot)?;
        let start_row = usize::from(start.row);
        let end_row = usize::from(end.row);
        if row_index < start_row || row_index > end_row {
            return None;
        }

        let row = snapshot.rows_data.get(row_index)?;
        let last_col = row.cells.len().checked_sub(1)?;
        let mut col_start = if row_index == start_row {
            usize::from(start.col).min(last_col)
        } else {
            0
        };
        let mut col_end = if row_index == end_row {
            usize::from(end.col).min(last_col)
        } else {
            last_col
        };
        if col_start > col_end {
            return None;
        }

        // Snap start left onto a wide character's lead cell so selecting its spacer never drops the glyph.
        if row
            .cells
            .get(col_start)
            .is_some_and(|cell| cell.display_width == 0)
            && col_start > 0
            && row
                .cells
                .get(col_start - 1)
                .is_some_and(|lead| lead.display_width == 2)
        {
            col_start -= 1;
        }

        // Snap end right onto a wide character's spacer cell so the full 2-column glyph highlights cleanly.
        if row
            .cells
            .get(col_end)
            .is_some_and(|cell| cell.display_width == 2)
            && col_end + 1 < row.cells.len()
            && row
                .cells
                .get(col_end + 1)
                .is_some_and(|spacer| spacer.display_width == 0)
        {
            col_end += 1;
        }

        Some((col_start, col_end))
    }
}

/// Converts window pixel coordinates into a clamped 0-based terminal cell coordinate.
///
/// Returns `None` when grid dimensions are zero or any geometry parameter is non-finite / non-positive.
#[allow(clippy::too_many_arguments)]
pub fn hit_test_terminal_cell(
    pixel_x: f32,
    pixel_y: f32,
    bounds_origin_x: f32,
    bounds_origin_y: f32,
    padding_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
    cols: u16,
    rows: u16,
) -> Option<TerminalCellPoint> {
    if cols == 0
        || rows == 0
        || !pixel_x.is_finite()
        || !pixel_y.is_finite()
        || !bounds_origin_x.is_finite()
        || !bounds_origin_y.is_finite()
        || !padding_px.is_finite()
        || padding_px < 0.0
        || !cell_width_px.is_finite()
        || cell_width_px <= 0.0
        || !line_height_px.is_finite()
        || line_height_px <= 0.0
    {
        return None;
    }

    let rel_x = pixel_x - (bounds_origin_x + padding_px);
    let rel_y = pixel_y - (bounds_origin_y + padding_px);

    let max_col = cols.saturating_sub(1);
    let max_row = rows.saturating_sub(1);
    let col = clamp_grid_index((rel_x / cell_width_px).floor(), max_col);
    let row = clamp_grid_index((rel_y / line_height_px).floor(), max_row);

    Some(TerminalCellPoint { col, row })
}

/// Extracts clean clipboard text for `selection` from `snapshot`.
///
/// Skips wide-character spacer cells (`display_width == 0`), substitutes `' '` for empty or
/// concealed (`invisible`) cells, joins contiguous soft-wrapped rows without spurious newlines,
/// trims trailing spaces on hard-terminated lines, and drops trailing empty lines.
pub fn extract_selected_text(snapshot: &TerminalSnapshot, selection: &TerminalSelection) -> String {
    let Some((start, end)) = selection.normalized_bounds(snapshot) else {
        return String::new();
    };
    let start_row = usize::from(start.row);
    let end_row = usize::from(end.row);

    let mut logical_lines: Vec<String> = Vec::new();
    let mut current_line = String::new();

    for row_index in start_row..=end_row {
        let Some(row) = snapshot.rows_data.get(row_index) else {
            break;
        };
        if let Some((col_start, col_end)) = selection.row_col_range(snapshot, row_index) {
            for cell in &row.cells[col_start..=col_end] {
                if cell.display_width == 0 {
                    continue;
                }
                if cell.text.is_empty() || cell.style.invisible {
                    current_line.push(' ');
                } else {
                    current_line.push_str(&cell.text);
                }
            }
        }

        // Preserve trailing spaces across soft-wrapped row boundaries; trim only when a logical line ends.
        let joins_next_row = row_index < end_row && row.wrapped;
        if !joins_next_row {
            logical_lines.push(current_line.trim_end_matches(' ').to_string());
            current_line.clear();
        }
    }

    let last_non_empty = logical_lines.iter().rposition(|line| !line.is_empty());
    match last_non_empty {
        Some(end_index) => logical_lines[..=end_index].join("\n"),
        None => String::new(),
    }
}

fn clamp_grid_index(raw: f32, max_index: u16) -> u16 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    let max_f32 = f32::from(max_index);
    if raw >= max_f32 {
        return max_index;
    }
    raw as u16
}

fn clamp_point(snapshot: &TerminalSnapshot, point: TerminalCellPoint) -> Option<TerminalCellPoint> {
    let last_row = snapshot.rows_data.len().checked_sub(1)?;
    let row_index = usize::from(point.row).min(last_row);
    let last_col = snapshot
        .rows_data
        .get(row_index)?
        .cells
        .len()
        .checked_sub(1)?;
    let col_index = usize::from(point.col).min(last_col);
    Some(TerminalCellPoint {
        col: u16::try_from(col_index).ok()?,
        row: u16::try_from(row_index).ok()?,
    })
}

fn logical_line_row_bounds(snapshot: &TerminalSnapshot, row_index: usize) -> (usize, usize) {
    let mut top = row_index;
    while top > 0
        && snapshot
            .rows_data
            .get(top - 1)
            .is_some_and(|row| row.wrapped)
    {
        top -= 1;
    }

    let mut bottom = row_index;
    while bottom + 1 < snapshot.rows_data.len()
        && snapshot
            .rows_data
            .get(bottom)
            .is_some_and(|row| row.wrapped)
    {
        bottom += 1;
    }

    (top, bottom)
}

fn expand_word_bounds(
    snapshot: &TerminalSnapshot,
    point: TerminalCellPoint,
) -> Option<(TerminalCellPoint, TerminalCellPoint)> {
    let row_index = usize::from(point.row);
    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, row_index);

    // Snap spacer clicks onto their lead cell so double-clicking the right half of a wide glyph matches.
    let mut target_col = usize::from(point.col);
    if let Some(row) = snapshot.rows_data.get(row_index)
        && row
            .cells
            .get(target_col)
            .is_some_and(|cell| cell.display_width == 0)
        && target_col > 0
        && row
            .cells
            .get(target_col - 1)
            .is_some_and(|lead| lead.display_width == 2)
    {
        target_col -= 1;
    }

    let mut flat_cells: Vec<(TerminalCellPoint, CellWordClass)> = Vec::new();
    let mut target_flat_index: Option<usize> = None;

    for r in top_row..=bottom_row {
        let Some(row) = snapshot.rows_data.get(r) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(r) else {
            continue;
        };
        for (c, cell) in row.cells.iter().enumerate() {
            if cell.display_width == 0 {
                continue;
            }
            let Ok(col_u16) = u16::try_from(c) else {
                continue;
            };
            let current_index = flat_cells.len();
            flat_cells.push((
                TerminalCellPoint {
                    col: col_u16,
                    row: row_u16,
                },
                classify_cell(cell),
            ));
            if r == row_index && c == target_col {
                target_flat_index = Some(current_index);
            }
        }
    }

    let idx = target_flat_index?;
    let (_, target_class) = flat_cells.get(idx).copied()?;

    let mut left = idx;
    while left > 0
        && flat_cells
            .get(left - 1)
            .is_some_and(|(_, class)| *class == target_class)
    {
        left -= 1;
    }

    let mut right = idx;
    while right + 1 < flat_cells.len()
        && flat_cells
            .get(right + 1)
            .is_some_and(|(_, class)| *class == target_class)
    {
        right += 1;
    }

    let (start_point, _) = flat_cells.get(left).copied()?;
    let (end_point, _) = flat_cells.get(right).copied()?;
    Some((start_point, end_point))
}

fn classify_cell(cell: &TerminalCell) -> CellWordClass {
    if cell.text.is_empty() || cell.style.invisible || cell.text.chars().all(char::is_whitespace) {
        return CellWordClass::Whitespace;
    }
    if cell.text.chars().all(is_word_char) {
        return CellWordClass::Word;
    }
    CellWordClass::Delimiter
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '-' | '.' | '/' | ':' | '~' | '@' | '+' | '%' | '#' | '?' | '&' | '=' | '$'
        )
}
