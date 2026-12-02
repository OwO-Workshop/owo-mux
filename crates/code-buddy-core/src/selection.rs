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

/// Cached rendered geometry of the terminal canvas grid used for pixel-to-cell hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalGridGeometry {
    pub bounds_origin_x: f32,
    pub bounds_origin_y: f32,
    pub padding_px: f32,
    pub cell_width_px: f32,
    pub line_height_px: f32,
    pub cols: u16,
    pub rows: u16,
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

/// Character class used by double-click word selection to group contiguous word, whitespace, or delimiter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellWordClass {
    /// Blank, invisible, or whitespace cell.
    Whitespace,
    /// Alphanumeric or path/URL token character (`_`, `-`, `.`, `/`, `:`, etc.).
    Word,
    /// Punctuation or symbol boundary separating words.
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
        let last_row = snapshot.row_count().checked_sub(1)?;
        let last_col = snapshot.row_cells(last_row)?.len().checked_sub(1)?;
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
                if clamped_anchor == clamped_focus {
                    return Some((anchor_start, anchor_end));
                }
                let (focus_start, focus_end) = expand_word_bounds(snapshot, clamped_focus)?;
                Some((anchor_start.min(focus_start), anchor_end.max(focus_end)))
            }
            TerminalSelectionMode::Line => {
                let first_row = usize::from(clamped_anchor.row.min(clamped_focus.row));
                let last_row = usize::from(clamped_anchor.row.max(clamped_focus.row));
                let (top_row, _) = logical_line_row_bounds(snapshot, first_row);
                let (_, bottom_row) = logical_line_row_bounds(snapshot, last_row);
                let bottom_last_col = snapshot.row_cells(bottom_row)?.len().checked_sub(1)?;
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
        row_col_range_for_bounds(snapshot, start, end, row_index)
    }

    /// Returns the inclusive `(start_col, end_col)` cell span on `row_index` for pre-resolved `(start, end)` bounds.
    ///
    /// Callers iterating across rows should resolve `normalized_bounds` once and pass them here to avoid
    /// repeating word/line boundary scans on every row.
    /// Computes the inclusive highlighted column range `(start_col, end_col)` on `row_index` from pre-resolved selection bounds.
    pub fn row_col_range_for_bounds(
        snapshot: &TerminalSnapshot,
        start: TerminalCellPoint,
        end: TerminalCellPoint,
        row_index: usize,
    ) -> Option<(usize, usize)> {
        row_col_range_for_bounds(snapshot, start, end, row_index)
    }
}

fn row_col_range_for_bounds(
    snapshot: &TerminalSnapshot,
    start: TerminalCellPoint,
    end: TerminalCellPoint,
    row_index: usize,
) -> Option<(usize, usize)> {
    let start_row = usize::from(start.row);
    let end_row = usize::from(end.row);
    if row_index < start_row || row_index > end_row {
        return None;
    }

    let cells = snapshot.row_cells(row_index)?;
    let last_col = cells.len().checked_sub(1)?;
    let raw_start = if row_index == start_row {
        usize::from(start.col).min(last_col)
    } else {
        0
    };
    let mut col_end = if row_index == end_row {
        usize::from(end.col).min(last_col)
    } else {
        last_col
    };
    if raw_start > col_end {
        return None;
    }

    let col_start = snap_spacer_to_lead_col(cells, raw_start);

    // Snap end right onto a wide character's spacer cell so the full 2-column glyph highlights cleanly.
    if cells
        .get(col_end)
        .is_some_and(|cell| cell.display_width == 2)
        && col_end + 1 < cells.len()
        && cells
            .get(col_end + 1)
            .is_some_and(|spacer| spacer.display_width == 0)
    {
        col_end += 1;
    }

    Some((col_start, col_end))
}

/// Converts window pixel coordinates into a clamped 0-based terminal cell coordinate.
///
/// Returns `None` when grid dimensions are zero or any geometry parameter is non-finite / non-positive.
pub fn hit_test_terminal_cell(
    pixel_x: f32,
    pixel_y: f32,
    geometry: TerminalGridGeometry,
) -> Option<TerminalCellPoint> {
    if geometry.cols == 0
        || geometry.rows == 0
        || !pixel_x.is_finite()
        || !pixel_y.is_finite()
        || !geometry.bounds_origin_x.is_finite()
        || !geometry.bounds_origin_y.is_finite()
        || !geometry.padding_px.is_finite()
        || geometry.padding_px < 0.0
        || !geometry.cell_width_px.is_finite()
        || geometry.cell_width_px <= 0.0
        || !geometry.line_height_px.is_finite()
        || geometry.line_height_px <= 0.0
    {
        return None;
    }

    let rel_x = pixel_x - (geometry.bounds_origin_x + geometry.padding_px);
    let rel_y = pixel_y - (geometry.bounds_origin_y + geometry.padding_px);

    // `cols` and `rows` are verified > 0 above; convert counts into inclusive max 0-based indices.
    let max_col = geometry.cols.checked_sub(1)?;
    let max_row = geometry.rows.checked_sub(1)?;
    let col = clamp_grid_index((rel_x / geometry.cell_width_px).floor(), max_col);
    let row = clamp_grid_index((rel_y / geometry.line_height_px).floor(), max_row);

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
        let Some(cells) = snapshot.row_cells(row_index) else {
            break;
        };
        let Some(meta) = snapshot.row_meta(row_index) else {
            break;
        };
        if let Some((col_start, col_end)) =
            row_col_range_for_bounds(snapshot, start, end, row_index)
            && let Some(selected_cells) = cells.get(col_start..=col_end)
        {
            for cell in selected_cells {
                if cell.display_width == 0 {
                    continue;
                }
                snapshot.push_cell_text(cell, &mut current_line);
            }
        }

        // Preserve trailing spaces across soft-wrapped row boundaries; trim only when a logical line ends.
        let joins_next_row = row_index < end_row && meta.wrapped;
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

/// Snaps a zero-width spacer tail column left onto its preceding 2-column wide lead cell.
pub(crate) fn snap_spacer_to_lead_col(cells: &[TerminalCell], col_index: usize) -> usize {
    if cells
        .get(col_index)
        .is_some_and(|cell| cell.display_width == 0)
        && col_index > 0
        && cells
            .get(col_index - 1)
            .is_some_and(|lead| lead.display_width == 2)
    {
        col_index - 1
    } else {
        col_index
    }
}

/// Clamps a floating-point cell index into `0..=max_index`, mapping `NaN`/negative to `0` and `+inf` to `max_index`.
fn clamp_grid_index(raw: f32, max_index: u16) -> u16 {
    if raw.is_nan() || raw <= 0.0 {
        return 0;
    }
    let max_f32 = f32::from(max_index);
    if !raw.is_finite() || raw >= max_f32 {
        return max_index;
    }
    raw as u16
}

/// Clamps `point` into `snapshot`'s valid row and column bounds, returning `None` for empty snapshots or empty rows.
fn clamp_point(snapshot: &TerminalSnapshot, point: TerminalCellPoint) -> Option<TerminalCellPoint> {
    let last_row = snapshot.row_count().checked_sub(1)?;
    let row_index = usize::from(point.row).min(last_row);
    let last_col = snapshot.row_cells(row_index)?.len().checked_sub(1)?;
    let col_index = usize::from(point.col).min(last_col);
    Some(TerminalCellPoint {
        col: u16::try_from(col_index).ok()?,
        row: u16::try_from(row_index).ok()?,
    })
}

/// Returns the inclusive `(top_row, bottom_row)` span of the logical soft-wrapped line containing `row_index`.
pub fn logical_line_row_bounds(snapshot: &TerminalSnapshot, row_index: usize) -> (usize, usize) {
    let mut top = row_index;
    while top > 0 && snapshot.row_meta(top - 1).is_some_and(|meta| meta.wrapped) {
        top -= 1;
    }

    let mut bottom = row_index;
    while bottom + 1 < snapshot.row_count()
        && snapshot.row_meta(bottom).is_some_and(|meta| meta.wrapped)
    {
        bottom += 1;
    }

    (top, bottom)
}

/// Snaps a spacer tail cell left onto its wide lead cell, or a wrapped-margin spacer head onto the next row.
pub(crate) fn snap_logical_line_point(
    snapshot: &TerminalSnapshot,
    point: TerminalCellPoint,
    bottom_row: usize,
) -> Option<TerminalCellPoint> {
    let mut row_idx = usize::from(point.row);
    let mut col_idx = usize::from(point.col);
    let cells = snapshot.row_cells(row_idx)?;
    let meta = snapshot.row_meta(row_idx)?;
    if col_idx >= cells.len() {
        return None;
    }
    let snapped_col = snap_spacer_to_lead_col(cells, col_idx);
    if snapped_col != col_idx {
        col_idx = snapped_col;
    } else if cells
        .get(col_idx)
        .is_some_and(|cell| cell.display_width == 0)
        && meta.wrapped
        && row_idx < bottom_row
    {
        row_idx += 1;
        col_idx = 0;
    }
    Some(TerminalCellPoint {
        col: u16::try_from(col_idx).ok()?,
        row: u16::try_from(row_idx).ok()?,
    })
}

/// Returns `true` when a terminal cell holds empty, invisible, or whitespace-only text.
pub(crate) fn is_blank_cell(snapshot: &TerminalSnapshot, cell: &TerminalCell) -> bool {
    if cell.glyph.is_empty() || cell.style.invisible {
        return true;
    }
    if let Some(ch) = cell.glyph.inline_char() {
        return ch.is_whitespace();
    }
    match snapshot.cell_grapheme(cell) {
        None => true,
        Some(text) => text.chars().all(char::is_whitespace),
    }
}

/// Expands a double-click anchor `point` to the inclusive `(start, end)` cell bounds of its word/run across soft wraps.
fn expand_word_bounds(
    snapshot: &TerminalSnapshot,
    point: TerminalCellPoint,
) -> Option<(TerminalCellPoint, TerminalCellPoint)> {
    let row_index = usize::from(point.row);
    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, row_index);
    let target_point = snap_logical_line_point(snapshot, point, bottom_row)?;

    let mut flat_cells: Vec<(TerminalCellPoint, CellWordClass)> = Vec::new();
    let mut exact_target_index: Option<usize> = None;

    for row_idx in top_row..=bottom_row {
        let Some(cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        for (col_idx, cell) in cells.iter().enumerate() {
            if cell.display_width == 0 {
                continue;
            }
            let Ok(col_u16) = u16::try_from(col_idx) else {
                continue;
            };
            let cell_point = TerminalCellPoint {
                col: col_u16,
                row: row_u16,
            };
            let current_index = flat_cells.len();
            flat_cells.push((cell_point, classify_cell(snapshot, cell)));
            if cell_point == target_point {
                exact_target_index = Some(current_index);
            }
        }
    }

    // If the clicked cell was an orphan zero-width spacer with no exact entry, fall back to the
    // nearest non-spacer cell in reading order so word selection never collapses.
    let target_index = match exact_target_index {
        Some(index) => index,
        None => {
            if flat_cells.is_empty() {
                return None;
            }
            match flat_cells.binary_search_by_key(&target_point, |(cell_point, _)| *cell_point) {
                Ok(index) => index,
                Err(insert_pos) => insert_pos.min(flat_cells.len().checked_sub(1)?),
            }
        }
    };
    let (_, target_class) = flat_cells.get(target_index).copied()?;

    let mut left = target_index;
    while left > 0
        && flat_cells
            .get(left - 1)
            .is_some_and(|(_, class)| *class == target_class)
    {
        left -= 1;
    }

    let mut right = target_index;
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

/// Classifies a terminal cell into `Whitespace`, `Word`, or `Delimiter` for double-click expansion.
fn classify_cell(snapshot: &TerminalSnapshot, cell: &TerminalCell) -> CellWordClass {
    if is_blank_cell(snapshot, cell) {
        return CellWordClass::Whitespace;
    }
    if let Some(ch) = cell.glyph.inline_char() {
        return if ch.is_whitespace() {
            CellWordClass::Whitespace
        } else if is_word_char(ch) {
            CellWordClass::Word
        } else {
            CellWordClass::Delimiter
        };
    }
    match snapshot.cell_grapheme(cell) {
        None => CellWordClass::Whitespace,
        Some(text) if text.chars().all(char::is_whitespace) => CellWordClass::Whitespace,
        Some(text) if text.chars().all(is_word_char) => CellWordClass::Word,
        Some(_) => CellWordClass::Delimiter,
    }
}

/// Returns `true` for characters grouped into a single word/path/URL token on double-click.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '-' | '.' | '/' | ':' | '~' | '@' | '+' | '%' | '#' | '?' | '&' | '=' | '$'
        )
}
