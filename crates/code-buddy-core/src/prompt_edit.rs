use crate::domain::SessionId;
use crate::input::{
    ClickCursorContext, ClickCursorTrigger, LogicalLineCell, MAX_CLICK_CURSOR_ARROW_STEPS,
    compute_editable_logical_bounds, max_editable_index, repeat_arrow_sequence, resolve_flat_index,
};
use crate::selection::{
    TerminalCellPoint, is_blank_cell, logical_line_row_bounds, snap_logical_line_point,
};
use crate::terminal::{CellSemanticContent, TerminalCell, TerminalRgb, TerminalSnapshot};

/// Timeout in milliseconds for Phase 2 of a 2-phase closed-loop multi-line cursor move.
/// 200 ms covers local and SSH/tmux PTY redraw round-trips while preventing stale late writes.
pub const PENDING_CURSOR_MOVE_TIMEOUT_MS: u64 = 200;

/// Minimum horizontal width (in columns) required for a rule, Unicode box, or shaded composer block.
/// 6 columns prevents small inline boxes or separator fragments from matching as prompt composers.
const MIN_PROMPT_BOX_WIDTH: usize = 6;

/// Minimum interior columns required inside a Unicode box (`left_border + >=2 interior + right_border`).
const MIN_UNICODE_BOX_SPAN: usize = 4;

/// Maximum leading blank spaces allowed before a prompt glyph (`❯`, `>`, `›`) on `box_top`.
const MAX_PROMPT_PREFIX_SPACES: usize = 4;

/// Maximum leading blank shaded padding rows tolerated above the prompt-glyph row in shaded composers (e.g. Codex CLI).
const MAX_SHADED_TOP_PADDING_ROWS: usize = 2;

/// Detection tier that produced a `PromptRegion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRegionLayer {
    /// Layer 1: OSC 133 `Input` / `Prompt` semantic shell cells.
    Osc133,
    /// Layer 2: High-confidence TUI prompt box (Unicode box, paired horizontal rules, or shaded composer block with prompt glyph).
    TuiPromptBox,
    /// Layer 3: Same-logical-line fallback (`Option+Click` or shell without OSC 133).
    LogicalLineFallback,
}

/// Inclusive interior editable column bounds `[min_col, max_col]` for one row inside a `PromptRegion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptRowSpan {
    /// 0-based viewport row index.
    pub row: u16,
    /// Inclusive first editable column on this row (excluding left border and prompt gutter).
    pub min_col: u16,
    /// Inclusive last editable column on this row (excluding right border).
    pub max_col: u16,
}

/// Detected editable prompt region in a `TerminalSnapshot`, shared by cursor click-positioning and selection editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRegion {
    /// Detection tier that matched this prompt region.
    pub layer: PromptRegionLayer,
    /// Inclusive top editable viewport row (`rows.first().row`).
    pub box_top: u16,
    /// Inclusive bottom editable viewport row (`rows.last().row`).
    pub box_bottom: u16,
    /// Inclusive outer left column of the box/gutter (clicks inside `outer_left..min_col` clamp to `min_col`).
    pub outer_left: u16,
    /// Inclusive outer right column of the box (clicks past text up to `outer_right` clamp to editable line end).
    pub outer_right: u16,
    /// Per-row interior editable spans in ascending `row` order covering `box_top..=box_bottom`.
    pub rows: Vec<PromptRowSpan>,
}

impl PromptRegion {
    /// Returns the interior editable span for `row`, or `None` if `row` lies outside this region.
    pub fn row_span(&self, row: u16) -> Option<PromptRowSpan> {
        self.rows.iter().copied().find(|span| span.row == row)
    }

    /// Returns `true` when `row` lies within `box_top..=box_bottom`.
    pub const fn contains_row(&self, row: u16) -> bool {
        row >= self.box_top && row <= self.box_bottom
    }

    /// Returns `true` when `point` lies inside this region's outer row and column bounds.
    pub const fn contains_point_within_box(&self, point: TerminalCellPoint) -> bool {
        self.contains_row(point.row)
            && point.col >= self.outer_left
            && point.col <= self.outer_right
    }

    /// Returns the 0-based row offset relative to `box_top`, or `None` if `row` lies outside `box_top..=box_bottom`.
    pub const fn row_offset(&self, row: u16) -> Option<u16> {
        if self.contains_row(row) {
            Some(row - self.box_top)
        } else {
            None
        }
    }
}

/// Source used to locate the active editing cursor inside a `PromptRegion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorSource {
    /// Visible VT hardware cursor (`snapshot.cursor.visible == true`).
    Hardware,
    /// Unique single-grapheme `style.inverse == true` cell strictly inside a Layer 2 `TuiPromptBox`.
    SoftwareInverse,
}

/// Effective editing cursor position and detection source inside a `PromptRegion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveCursor {
    /// 0-based viewport cell coordinate of the cursor (snapped to lead cell for wide graphemes).
    pub point: TerminalCellPoint,
    /// Whether the cursor came from the hardware VT cursor or a software inverse cell.
    pub source: CursorSource,
}

/// Short-lived Phase 2 state awaiting the next PTY redraw after cross-row `Up`/`Down` arrows were emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCursorMove {
    /// Session that owns this pending 2-phase move.
    pub session_id: SessionId,
    /// Original clicked cell target (row + col).
    pub target: TerminalCellPoint,
    /// Target row offset relative to `region.box_top` when Phase 1 was armed.
    pub target_row_offset: u16,
    /// Prompt region layer (`Osc133` or `TuiPromptBox`) that authorized this cross-row move.
    pub region_layer: PromptRegionLayer,
    /// Monotonic millisecond deadline (`armed_at_ms + PENDING_CURSOR_MOVE_TIMEOUT_MS`) after which this move expires.
    pub deadline_ms: u64,
    /// Cursor row before Phase 1 arrows were emitted.
    pub initial_cursor_row: u16,
}

/// Pure output of planning a click-to-position cursor gesture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickCursorPlan {
    /// Single-phase horizontal `Left`/`Right` arrow burst emitted immediately.
    Immediate(Vec<u8>),
    /// Phase 1 vertical `Up`/`Down` arrow burst plus Phase 2 state awaiting the next PTY redraw.
    TwoPhase {
        /// Vertical arrow bytes to write immediately.
        initial_bytes: Vec<u8>,
        /// Closed-loop Phase 2 state to resolve on the next redraw.
        pending: PendingCursorMove,
    },
}

/// Matched Unicode box-drawing corner and side glyphs for one border family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BoxBorderFamily {
    top_left: char,
    top_right: char,
    bottom_left: char,
    bottom_right: char,
    vertical: char,
}

/// Supported Unicode box-drawing border families (`╭─│╰─`, `┌─│└─`, `┏━┃┗━`, `╔═║╚═`).
const UNICODE_BOX_FAMILIES: [BoxBorderFamily; 4] = [
    BoxBorderFamily {
        top_left: '╭',
        top_right: '╮',
        bottom_left: '╰',
        bottom_right: '╯',
        vertical: '│',
    },
    BoxBorderFamily {
        top_left: '┌',
        top_right: '┐',
        bottom_left: '└',
        bottom_right: '┘',
        vertical: '│',
    },
    BoxBorderFamily {
        top_left: '┏',
        top_right: '┓',
        bottom_left: '┗',
        bottom_right: '┛',
        vertical: '┃',
    },
    BoxBorderFamily {
        top_left: '╔',
        top_right: '╗',
        bottom_left: '╚',
        bottom_right: '╝',
        vertical: '║',
    },
];

/// Returns `true` for box-drawing horizontal rule characters (`─`, `━`, `═`).
const fn is_horizontal_rule_char(ch: char) -> bool {
    matches!(ch, '─' | '━' | '═')
}

/// Returns `true` for recognized coding-harness prompt glyphs (`❯`, `>`, `›`).
const fn is_prompt_glyph(ch: char) -> bool {
    matches!(ch, '❯' | '>' | '›')
}

/// Computes the minimum width (in columns) required for a full-width rule or shaded composer span.
fn min_composer_span_width(cols: u16) -> usize {
    let total = usize::from(cols);
    (total / 2).max(MIN_PROMPT_BOX_WIDTH).min(total)
}

/// Returns the first and last non-blank column indices on `row_index`, ignoring zero-width spacers.
fn row_non_blank_col_bounds(
    snapshot: &TerminalSnapshot,
    row_index: usize,
) -> Option<(usize, usize)> {
    let cells = snapshot.row_cells(row_index)?;
    let first = cells
        .iter()
        .position(|cell| cell.display_width > 0 && !is_blank_cell(snapshot, cell))?;
    let last = cells
        .iter()
        .rposition(|cell| cell.display_width > 0 && !is_blank_cell(snapshot, cell))?;
    Some((first, last))
}

/// Returns `true` when every non-spacer cell on `row_index` within `start..=end` is blank and non-inverse.
fn is_span_blank_and_uninverted(
    snapshot: &TerminalSnapshot,
    row_index: usize,
    start_col: usize,
    end_col: usize,
) -> bool {
    let Some(cells) = snapshot.row_cells(row_index) else {
        return true;
    };
    let Some(slice) = cells.get(start_col..=end_col) else {
        return true;
    };
    slice.iter().all(|cell| {
        cell.display_width == 0 || (is_blank_cell(snapshot, cell) && !cell.style.inverse)
    })
}

/// Checks if `row_index` starts with a prompt glyph (`❯`, `>`, `›`) within `inner_left..=inner_right`
/// and returns the inclusive editable start column immediately following the prompt gutter.
fn find_prompt_glyph_editable_start(
    snapshot: &TerminalSnapshot,
    row_index: usize,
    inner_left: usize,
    inner_right: usize,
) -> Option<usize> {
    if inner_left > inner_right {
        return None;
    }
    let cells = snapshot.row_cells(row_index)?;
    let search_limit = inner_left
        .saturating_add(MAX_PROMPT_PREFIX_SPACES)
        .min(inner_right);

    let mut glyph_col: Option<usize> = None;
    for col in inner_left..=search_limit {
        let cell = cells.get(col)?;
        if cell.display_width == 0 {
            continue;
        }
        if is_blank_cell(snapshot, cell) && !cell.style.inverse {
            continue;
        }
        glyph_col = Some(col);
        break;
    }

    let glyph_col = glyph_col?;
    let glyph_cell = cells.get(glyph_col)?;
    let ch = glyph_cell.glyph.inline_char()?;
    if !is_prompt_glyph(ch) {
        return None;
    }

    let after_glyph = glyph_col.checked_add(usize::from(glyph_cell.display_width))?;
    if after_glyph > inner_right {
        return None;
    }

    let next_cell = cells.get(after_glyph)?;
    let next_is_blank = is_blank_cell(snapshot, next_cell);
    if ch == '>' && !next_is_blank {
        return None;
    }

    let editable_start = if next_is_blank && !next_cell.style.inverse {
        after_glyph.saturating_add(1).min(inner_right)
    } else {
        after_glyph
    };
    Some(editable_start)
}

/// Validated structural geometry of a detected Layer 2 TUI prompt box.
#[derive(Debug, Clone, Copy)]
struct TuiBoxGeometry {
    box_top: usize,
    box_bottom: usize,
    outer_left: usize,
    outer_right: usize,
    inner_left: usize,
    inner_right: usize,
    box_top_min_col: usize,
}

/// Builds a `PromptRegion` for a Layer 2 TUI prompt box from validated row and interior column bounds.
fn build_tui_prompt_region(
    snapshot: &TerminalSnapshot,
    geometry: TuiBoxGeometry,
) -> Option<PromptRegion> {
    if geometry.box_top > geometry.box_bottom || geometry.inner_left > geometry.inner_right {
        return None;
    }
    let box_top_u16 = u16::try_from(geometry.box_top).ok()?;
    let box_bottom_u16 = u16::try_from(geometry.box_bottom).ok()?;
    let outer_left_u16 = u16::try_from(geometry.outer_left).ok()?;
    let outer_right_u16 = u16::try_from(geometry.outer_right).ok()?;
    let max_col_u16 = u16::try_from(geometry.inner_right).ok()?;

    let continuation_min_col = compute_continuation_min_col(
        snapshot,
        geometry.box_top,
        geometry.box_bottom,
        geometry.inner_left,
        geometry.box_top_min_col,
    );

    let mut rows = Vec::with_capacity(geometry.box_bottom - geometry.box_top + 1);
    for row_idx in geometry.box_top..=geometry.box_bottom {
        let row_u16 = u16::try_from(row_idx).ok()?;
        let min_col = if row_idx == geometry.box_top {
            geometry.box_top_min_col
        } else {
            continuation_min_col
        };
        rows.push(PromptRowSpan {
            row: row_u16,
            min_col: u16::try_from(min_col.min(geometry.inner_right)).ok()?,
            max_col: max_col_u16,
        });
    }

    Some(PromptRegion {
        layer: PromptRegionLayer::TuiPromptBox,
        box_top: box_top_u16,
        box_bottom: box_bottom_u16,
        outer_left: outer_left_u16,
        outer_right: outer_right_u16,
        rows,
    })
}

/// Computes the leftmost editable column for continuation rows `box_top + 1..=box_bottom`.
///
/// Preserves hanging indent (`box_top_min_col`) when all continuation rows leave `inner_left..box_top_min_col`
/// blank, or relaxes to the earliest non-blank/cursor column when continuation lines wrap flush-left.
fn compute_continuation_min_col(
    snapshot: &TerminalSnapshot,
    box_top: usize,
    box_bottom: usize,
    inner_left: usize,
    box_top_min_col: usize,
) -> usize {
    if box_top >= box_bottom || inner_left >= box_top_min_col {
        return box_top_min_col;
    }

    let mut earliest = box_top_min_col;
    for row_idx in (box_top + 1)..=box_bottom {
        if snapshot.cursor.visible && usize::from(snapshot.cursor.row) == row_idx {
            let cursor_col = usize::from(snapshot.cursor.col);
            if cursor_col >= inner_left && cursor_col < earliest {
                earliest = cursor_col;
            }
        }
        let Some(cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        for col in inner_left..earliest {
            if let Some(cell) = cells.get(col)
                && cell.display_width > 0
                && (!is_blank_cell(snapshot, cell) || cell.style.inverse)
            {
                earliest = col;
                break;
            }
        }
    }
    earliest
}

/// Checks whether `row_index` is a Unicode box top border and returns `(family, left_col, right_col)`.
fn match_unicode_box_top_border(
    snapshot: &TerminalSnapshot,
    row_index: usize,
) -> Option<(BoxBorderFamily, usize, usize)> {
    let (left_col, right_col) = row_non_blank_col_bounds(snapshot, row_index)?;
    let width = right_col.checked_sub(left_col)?.checked_add(1)?;
    if width < MIN_PROMPT_BOX_WIDTH.max(MIN_UNICODE_BOX_SPAN) {
        return None;
    }
    let cells = snapshot.row_cells(row_index)?;
    let left_ch = cells.get(left_col)?.glyph.inline_char()?;
    let right_ch = cells.get(right_col)?.glyph.inline_char()?;
    let family = UNICODE_BOX_FAMILIES
        .iter()
        .copied()
        .find(|fam| fam.top_left == left_ch && fam.top_right == right_ch)?;

    if !is_mostly_horizontal_border(cells, left_col + 1, right_col - 1) {
        return None;
    }
    Some((family, left_col, right_col))
}

/// Checks whether `row_index` is the matching bottom border for `(family, left_col, right_col)`.
fn matches_unicode_box_bottom_border(
    snapshot: &TerminalSnapshot,
    row_index: usize,
    family: BoxBorderFamily,
    left_col: usize,
    right_col: usize,
) -> bool {
    let Some((first_col, last_col)) = row_non_blank_col_bounds(snapshot, row_index) else {
        return false;
    };
    if first_col != left_col || last_col != right_col {
        return false;
    }
    let Some(cells) = snapshot.row_cells(row_index) else {
        return false;
    };
    let left_matches =
        cells.get(left_col).and_then(|c| c.glyph.inline_char()) == Some(family.bottom_left);
    let right_matches =
        cells.get(right_col).and_then(|c| c.glyph.inline_char()) == Some(family.bottom_right);
    left_matches && right_matches && is_mostly_horizontal_border(cells, left_col + 1, right_col - 1)
}

/// Returns `true` when at least half of interior border cells in `start..=end` are horizontal rules.
fn is_mostly_horizontal_border(cells: &[TerminalCell], start: usize, end: usize) -> bool {
    if start > end {
        return false;
    }
    let Some(slice) = cells.get(start..=end) else {
        return false;
    };
    let total = slice.iter().filter(|cell| cell.display_width > 0).count();
    if total == 0 {
        return false;
    }
    let rule_count = slice
        .iter()
        .filter(|cell| {
            cell.display_width > 0
                && cell
                    .glyph
                    .inline_char()
                    .is_some_and(is_horizontal_rule_char)
        })
        .count();
    rule_count.saturating_mul(2) >= total
}

/// Returns `true` when `row_index` has `vertical` box walls at both `left_col` and `right_col`.
fn row_has_vertical_walls(
    snapshot: &TerminalSnapshot,
    row_index: usize,
    vertical: char,
    left_col: usize,
    right_col: usize,
) -> bool {
    let Some(cells) = snapshot.row_cells(row_index) else {
        return false;
    };
    let left_ok = cells
        .get(left_col)
        .and_then(|cell| cell.glyph.inline_char())
        == Some(vertical);
    let right_ok = cells
        .get(right_col)
        .and_then(|cell| cell.glyph.inline_char())
        == Some(vertical);
    left_ok && right_ok
}

/// Detects a Unicode-boxed TUI prompt (`╭─│╰─`, `┌─│└─`, `┏━┃┗━`, `╔═║╚═`) enclosing `target_row`.
fn detect_unicode_box_prompt(
    snapshot: &TerminalSnapshot,
    target_row: usize,
) -> Option<PromptRegion> {
    if target_row == 0 || target_row + 1 >= snapshot.row_count() {
        return None;
    }
    if match_unicode_box_top_border(snapshot, target_row).is_some() {
        return None;
    }

    let mut top_match: Option<(usize, BoxBorderFamily, usize, usize)> = None;
    for candidate_top in (0..target_row).rev() {
        if let Some((family, left_col, right_col)) =
            match_unicode_box_top_border(snapshot, candidate_top)
        {
            let all_walls = ((candidate_top + 1)..=target_row).all(|row| {
                row_has_vertical_walls(snapshot, row, family.vertical, left_col, right_col)
            });
            if all_walls {
                top_match = Some((candidate_top, family, left_col, right_col));
            }
            break;
        }
    }

    let (top_border, family, left_col, right_col) = top_match?;
    let mut bottom_border: Option<usize> = None;
    for candidate_bottom in (target_row + 1)..snapshot.row_count() {
        if matches_unicode_box_bottom_border(
            snapshot,
            candidate_bottom,
            family,
            left_col,
            right_col,
        ) {
            bottom_border = Some(candidate_bottom);
            break;
        }
        if !row_has_vertical_walls(
            snapshot,
            candidate_bottom,
            family.vertical,
            left_col,
            right_col,
        ) {
            return None;
        }
    }

    let bottom_border = bottom_border?;
    let box_top = top_border + 1;
    let box_bottom = bottom_border - 1;
    let inner_left = left_col + 1;
    let inner_right = right_col.checked_sub(1)?;
    let box_top_min_col =
        find_prompt_glyph_editable_start(snapshot, box_top, inner_left, inner_right)?;

    build_tui_prompt_region(
        snapshot,
        TuiBoxGeometry {
            box_top,
            box_bottom,
            outer_left: left_col,
            outer_right: right_col,
            inner_left,
            inner_right,
            box_top_min_col,
        },
    )
}

/// Checks whether `row_index` is a horizontal rule (`─`/`━`/`═`) and returns `(left_col, right_col)`.
fn match_horizontal_rule_row(
    snapshot: &TerminalSnapshot,
    row_index: usize,
) -> Option<(usize, usize)> {
    let (left_col, right_col) = row_non_blank_col_bounds(snapshot, row_index)?;
    let width = right_col.checked_sub(left_col)?.checked_add(1)?;
    if width < min_composer_span_width(snapshot.cols) {
        return None;
    }
    let cells = snapshot.row_cells(row_index)?;
    let slice = cells.get(left_col..=right_col)?;
    let all_rules = slice.iter().all(|cell| {
        cell.display_width == 0
            || cell
                .glyph
                .inline_char()
                .is_some_and(is_horizontal_rule_char)
    });
    all_rules.then_some((left_col, right_col))
}

/// Detects a Claude Code style prompt enclosed by paired horizontal rules (`─`, `━`, `═`) around `target_row`.
fn detect_paired_rule_prompt(
    snapshot: &TerminalSnapshot,
    target_row: usize,
) -> Option<PromptRegion> {
    if target_row == 0 || target_row + 1 >= snapshot.row_count() {
        return None;
    }
    if match_horizontal_rule_row(snapshot, target_row).is_some() {
        return None;
    }

    let (top_rule, (top_left, top_right)) = (0..target_row)
        .rev()
        .find_map(|row| match_horizontal_rule_row(snapshot, row).map(|bounds| (row, bounds)))?;

    let (bottom_rule, (bottom_left, bottom_right)) = ((target_row + 1)..snapshot.row_count())
        .find_map(|row| match_horizontal_rule_row(snapshot, row).map(|bounds| (row, bounds)))?;

    if top_left != bottom_left || top_right != bottom_right {
        return None;
    }

    let box_top = top_rule + 1;
    let box_bottom = bottom_rule - 1;
    let box_top_min_col = find_prompt_glyph_editable_start(snapshot, box_top, top_left, top_right)?;

    build_tui_prompt_region(
        snapshot,
        TuiBoxGeometry {
            box_top,
            box_bottom,
            outer_left: top_left,
            outer_right: top_right,
            inner_left: top_left,
            inner_right: top_right,
            box_top_min_col,
        },
    )
}

/// Finds the longest contiguous non-default-`bg` span `(left_col, right_col, bg)` on `row_index`.
///
/// Tolerates at most one `style.inverse == true` cell (and its optional wide spacer) bridging a span
/// so an inverse software cursor does not split a shaded composer row.
fn shaded_row_span(
    snapshot: &TerminalSnapshot,
    row_index: usize,
) -> Option<(usize, usize, TerminalRgb)> {
    let cells = snapshot.row_cells(row_index)?;
    let default_bg = snapshot.palette.default_bg;
    let min_width = min_composer_span_width(snapshot.cols);

    let mut best: Option<(usize, usize, TerminalRgb)> = None;
    let mut run_start: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;
    let mut run_inverse_bridges: usize = 0;

    for (col_idx, cell) in cells.iter().enumerate() {
        let cell_non_default_bg = cell.style.bg.filter(|&bg| bg != default_bg);
        match (run_start, run_bg, cell_non_default_bg) {
            (Some(start), Some(active_bg), Some(bg)) if bg == active_bg => {
                update_best_shaded_span(&mut best, start, col_idx, active_bg, min_width);
            }
            (Some(start), Some(active_bg), _)
                if cell.style.inverse && (cell.display_width == 0 || run_inverse_bridges == 0) =>
            {
                if cell.display_width > 0 {
                    run_inverse_bridges += 1;
                }
                update_best_shaded_span(&mut best, start, col_idx, active_bg, min_width);
            }
            (_, _, Some(bg)) => {
                run_start = Some(col_idx);
                run_bg = Some(bg);
                run_inverse_bridges = 0;
                update_best_shaded_span(&mut best, col_idx, col_idx, bg, min_width);
            }
            _ => {
                run_start = None;
                run_bg = None;
                run_inverse_bridges = 0;
            }
        }
    }

    best
}

/// Replaces `best` when `start..=end` meets `min_width` and is wider than the previous best span.
fn update_best_shaded_span(
    best: &mut Option<(usize, usize, TerminalRgb)>,
    start: usize,
    end: usize,
    bg: TerminalRgb,
    min_width: usize,
) {
    let width = end.saturating_sub(start).saturating_add(1);
    if width < min_width {
        return;
    }
    let is_longer = best.is_none_or(|(best_start, best_end, _)| {
        width > best_end.saturating_sub(best_start).saturating_add(1)
    });
    if is_longer {
        *best = Some((start, end, bg));
    }
}

/// Detects a contiguous non-default-`bg` shaded composer block (e.g. Codex CLI) enclosing `target_row`.
fn detect_shaded_composer_prompt(
    snapshot: &TerminalSnapshot,
    target_row: usize,
) -> Option<PromptRegion> {
    let (span_left, span_right, block_bg) = shaded_row_span(snapshot, target_row)?;

    let mut raw_top = target_row;
    while raw_top > 0
        && shaded_row_span(snapshot, raw_top - 1) == Some((span_left, span_right, block_bg))
    {
        raw_top -= 1;
    }

    let mut raw_bottom = target_row;
    while raw_bottom + 1 < snapshot.row_count()
        && shaded_row_span(snapshot, raw_bottom + 1) == Some((span_left, span_right, block_bg))
    {
        raw_bottom += 1;
    }

    let max_prompt_row = raw_top
        .saturating_add(MAX_SHADED_TOP_PADDING_ROWS)
        .min(raw_bottom);
    let mut box_top: Option<usize> = None;
    for row_idx in raw_top..=max_prompt_row {
        if !is_span_blank_and_uninverted(snapshot, row_idx, span_left, span_right) {
            box_top = Some(row_idx);
            break;
        }
    }
    let box_top = box_top?;
    let box_top_min_col =
        find_prompt_glyph_editable_start(snapshot, box_top, span_left, span_right)?;

    let had_top_padding = box_top > raw_top;
    let mut box_bottom = raw_bottom;
    if had_top_padding
        && box_bottom > box_top
        && is_span_blank_and_uninverted(snapshot, box_bottom, span_left, span_right)
        && !(snapshot.cursor.visible && usize::from(snapshot.cursor.row) == box_bottom)
    {
        box_bottom -= 1;
    }

    if target_row < box_top || target_row > box_bottom {
        return None;
    }

    build_tui_prompt_region(
        snapshot,
        TuiBoxGeometry {
            box_top,
            box_bottom,
            outer_left: span_left,
            outer_right: span_right,
            inner_left: span_left,
            inner_right: span_right,
            box_top_min_col,
        },
    )
}

/// Returns `true` when `row_index` contains at least one cell with `semantic_content == Input`.
fn row_has_osc133_input(snapshot: &TerminalSnapshot, row_index: usize) -> bool {
    snapshot.row_cells(row_index).is_some_and(|cells| {
        cells
            .iter()
            .any(|cell| cell.semantic_content == CellSemanticContent::Input)
    })
}

/// Returns `true` when `row_index` contains at least one cell with `semantic_content == Prompt`.
fn row_has_osc133_prompt(snapshot: &TerminalSnapshot, row_index: usize) -> bool {
    snapshot.row_cells(row_index).is_some_and(|cells| {
        cells
            .iter()
            .any(|cell| cell.semantic_content == CellSemanticContent::Prompt)
    })
}

/// Computes the editable `[min_col, max_col]` span for a single Layer 1 OSC 133 row.
fn osc133_row_span(snapshot: &TerminalSnapshot, row_index: usize) -> Option<PromptRowSpan> {
    let cells = snapshot.row_cells(row_index)?;
    let last_col = cells.len().checked_sub(1)?;
    let row_u16 = u16::try_from(row_index).ok()?;
    let cursor_col = (snapshot.cursor.visible && usize::from(snapshot.cursor.row) == row_index)
        .then_some(usize::from(snapshot.cursor.col).min(last_col));

    let (min_col, max_col) = if let Some(first_input) = cells
        .iter()
        .position(|cell| cell.semantic_content == CellSemanticContent::Input)
    {
        let min_c = cursor_col.map_or(first_input, |c| first_input.min(c));
        let trailing_prompt = cells
            .get(first_input.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic_content == CellSemanticContent::Prompt)
            })
            .map(|offset| first_input.saturating_add(1).saturating_add(offset));
        let max_c = trailing_prompt
            .and_then(|col| col.checked_sub(1))
            .unwrap_or(last_col)
            .max(min_c);
        (min_c, max_c)
    } else if let Some(cursor_c) = cursor_col {
        let last_prompt_before = cells.get(..=cursor_c).and_then(|prefix| {
            prefix
                .iter()
                .rposition(|cell| cell.semantic_content == CellSemanticContent::Prompt)
        });
        let min_c = last_prompt_before
            .map_or(0, |idx| idx.saturating_add(1).min(last_col))
            .min(cursor_c);
        let first_prompt_after = cells
            .get(cursor_c.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic_content == CellSemanticContent::Prompt)
            })
            .map(|offset| cursor_c.saturating_add(1).saturating_add(offset));
        let max_c = first_prompt_after
            .and_then(|col| col.checked_sub(1))
            .unwrap_or(last_col)
            .max(min_c);
        (min_c, max_c)
    } else {
        (0, last_col)
    };

    Some(PromptRowSpan {
        row: row_u16,
        min_col: u16::try_from(min_col).ok()?,
        max_col: u16::try_from(max_col).ok()?,
    })
}

/// Detects a Layer 1 OSC 133 prompt region containing `row` and the active visible hardware cursor.
pub fn detect_osc133_prompt_region(snapshot: &TerminalSnapshot, row: u16) -> Option<PromptRegion> {
    if !snapshot.cursor.visible {
        return None;
    }
    let row_index = usize::from(row);
    let cursor_row = usize::from(snapshot.cursor.row);
    if row_index >= snapshot.row_count() || cursor_row >= snapshot.row_count() {
        return None;
    }

    let (logical_top, logical_bottom) = logical_line_row_bounds(snapshot, row_index);
    let has_osc_in_logical = (logical_top..=logical_bottom)
        .any(|r| row_has_osc133_input(snapshot, r) || row_has_osc133_prompt(snapshot, r));
    if !has_osc_in_logical {
        return None;
    }

    let mut top = logical_top;
    while top > 0 && row_has_osc133_input(snapshot, top - 1) {
        let (prev_top, _) = logical_line_row_bounds(snapshot, top - 1);
        top = prev_top;
    }

    let mut bottom = logical_bottom;
    while bottom + 1 < snapshot.row_count() && row_has_osc133_input(snapshot, bottom + 1) {
        let (_, next_bottom) = logical_line_row_bounds(snapshot, bottom + 1);
        bottom = next_bottom;
    }

    if cursor_row < top || cursor_row > bottom {
        return None;
    }

    let mut rows = Vec::with_capacity(bottom - top + 1);
    for r in top..=bottom {
        rows.push(osc133_row_span(snapshot, r)?);
    }

    let last_col = snapshot.cols.checked_sub(1)?;
    Some(PromptRegion {
        layer: PromptRegionLayer::Osc133,
        box_top: u16::try_from(top).ok()?,
        box_bottom: u16::try_from(bottom).ok()?,
        outer_left: 0,
        outer_right: last_col,
        rows,
    })
}

/// Detects a high-confidence Layer 2 TUI prompt box enclosing `row`.
///
/// Tries structural detectors in order of specificity:
/// 1. Unicode box (`╭─│╰─`, `┌─│└─`, `┏━┃┗━`, `╔═║╚═`) with prompt glyph (`❯`/`>`/`›`) on `box_top`.
/// 2. Paired horizontal rules (`─`/`━`/`═`) with prompt glyph (`❯`/`>`/`›`) on `box_top`.
/// 3. Contiguous non-default-`bg` shaded composer block with prompt glyph (`❯`/`>`/`›`) on `box_top`.
pub fn detect_tui_prompt_box_at(snapshot: &TerminalSnapshot, row: u16) -> Option<PromptRegion> {
    let row_index = usize::from(row);
    if row_index >= snapshot.row_count() {
        return None;
    }
    detect_unicode_box_prompt(snapshot, row_index)
        .or_else(|| detect_paired_rule_prompt(snapshot, row_index))
        .or_else(|| detect_shaded_composer_prompt(snapshot, row_index))
}

/// Builds a Layer 3 same-logical-line fallback `PromptRegion` around the visible hardware cursor.
fn detect_logical_line_fallback(
    snapshot: &TerminalSnapshot,
    target_row: u16,
) -> Option<PromptRegion> {
    if !snapshot.cursor.visible {
        return None;
    }
    let cursor_row = usize::from(snapshot.cursor.row);
    let target_idx = usize::from(target_row);
    if cursor_row >= snapshot.row_count() || target_idx >= snapshot.row_count() {
        return None;
    }
    let (top, bottom) = logical_line_row_bounds(snapshot, cursor_row);
    if target_idx < top || target_idx > bottom {
        return None;
    }
    let last_col = snapshot.cols.checked_sub(1)?;
    let mut rows = Vec::with_capacity(bottom - top + 1);
    for r in top..=bottom {
        rows.push(PromptRowSpan {
            row: u16::try_from(r).ok()?,
            min_col: 0,
            max_col: last_col,
        });
    }
    Some(PromptRegion {
        layer: PromptRegionLayer::LogicalLineFallback,
        box_top: u16::try_from(top).ok()?,
        box_bottom: u16::try_from(bottom).ok()?,
        outer_left: 0,
        outer_right: last_col,
        rows,
    })
}

/// Runs tiered prompt-region detection (Layer 1 OSC 133, Layer 2 TUI prompt box, Layer 3 logical-line fallback).
pub fn detect_prompt_region(
    snapshot: &TerminalSnapshot,
    target_row: u16,
    trigger: ClickCursorTrigger,
    shell_integration_active: bool,
    cursor_at_prompt: bool,
) -> Option<PromptRegion> {
    let allow_osc133 =
        trigger == ClickCursorTrigger::OptionClick || !shell_integration_active || cursor_at_prompt;
    if allow_osc133 && let Some(region) = detect_osc133_prompt_region(snapshot, target_row) {
        return Some(region);
    }

    if let Some(region) = detect_tui_prompt_box_at(snapshot, target_row) {
        return Some(region);
    }

    let allow_logical_fallback =
        trigger == ClickCursorTrigger::OptionClick || !shell_integration_active;
    if allow_logical_fallback {
        return detect_logical_line_fallback(snapshot, target_row);
    }

    None
}

/// Scans `snapshot` for the active Layer 1 or Layer 2 prompt region containing the live editing cursor.
///
/// Useful for closed-loop re-detection when a bottom-anchored TUI prompt box shifts vertically between redraws.
pub fn detect_active_prompt_region(
    snapshot: &TerminalSnapshot,
) -> Option<(PromptRegion, EffectiveCursor)> {
    if snapshot.cursor.visible {
        if let Some(region) = detect_osc133_prompt_region(snapshot, snapshot.cursor.row)
            && let Some(cursor) = locate_effective_cursor(snapshot, &region)
        {
            return Some((region, cursor));
        }
        if let Some(region) = detect_tui_prompt_box_at(snapshot, snapshot.cursor.row)
            && let Some(cursor) = locate_effective_cursor(snapshot, &region)
        {
            return Some((region, cursor));
        }
        return None;
    }

    for row_idx in (0..snapshot.row_count()).rev() {
        let Some(cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        if !cells.iter().any(|cell| cell.style.inverse) {
            continue;
        }
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        if let Some(region) = detect_tui_prompt_box_at(snapshot, row_u16)
            && let Some(cursor) = locate_effective_cursor(snapshot, &region)
        {
            return Some((region, cursor));
        }
    }
    None
}

/// Locates the active editing cursor inside `region`, preferring a visible hardware cursor before falling back
/// to a unique single-grapheme `style.inverse == true` cell strictly inside a Layer 2 `TuiPromptBox`.
///
/// Refuses software-cursor fallback when `>= 2` inverse graphemes or multi-cell inverse spans exist inside `region`.
pub fn locate_effective_cursor(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
) -> Option<EffectiveCursor> {
    if snapshot.cursor.visible {
        let span = region.row_span(snapshot.cursor.row)?;
        let row_cells = snapshot.row_cells(usize::from(snapshot.cursor.row))?;
        if usize::from(snapshot.cursor.col) >= row_cells.len() {
            return None;
        }
        if region.layer == PromptRegionLayer::TuiPromptBox
            && (snapshot.cursor.col < span.min_col || snapshot.cursor.col > span.max_col)
        {
            return None;
        }
        let snapped = snap_logical_line_point(
            snapshot,
            TerminalCellPoint {
                col: snapshot.cursor.col,
                row: snapshot.cursor.row,
            },
            usize::from(region.box_bottom),
        )?;
        return Some(EffectiveCursor {
            point: snapped,
            source: CursorSource::Hardware,
        });
    }

    if region.layer != PromptRegionLayer::TuiPromptBox {
        return None;
    }

    let mut found: Option<(TerminalCellPoint, bool)> = None;
    for span in &region.rows {
        let row_idx = usize::from(span.row);
        let row_cells = snapshot.row_cells(row_idx)?;
        let start = usize::from(span.min_col);
        let end = usize::from(span.max_col).min(row_cells.len().checked_sub(1)?);
        for col_idx in start..=end {
            let cell = row_cells.get(col_idx)?;
            if cell.display_width == 0 {
                if cell.style.inverse {
                    let is_matching_wide_spacer = found.is_some_and(|(pt, is_wide)| {
                        is_wide
                            && pt.row == span.row
                            && usize::from(pt.col).saturating_add(1) == col_idx
                    });
                    if !is_matching_wide_spacer {
                        return None;
                    }
                }
                continue;
            }
            if cell.style.inverse {
                if found.is_some() {
                    return None;
                }
                let col_u16 = u16::try_from(col_idx).ok()?;
                found = Some((
                    TerminalCellPoint {
                        col: col_u16,
                        row: span.row,
                    },
                    cell.display_width == 2,
                ));
            }
        }
    }

    found.map(|(point, _)| EffectiveCursor {
        point,
        source: CursorSource::SoftwareInverse,
    })
}

/// Computes pure horizontal `Left`/`Right` arrows on the cursor's soft-wrapped logical line within `region`.
fn plan_horizontal_move_in_region(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    target: TerminalCellPoint,
    context: ClickCursorContext,
) -> Option<Vec<u8>> {
    let cursor_row = usize::from(cursor.point.row);
    let target_row = usize::from(target.row);
    let (raw_top, raw_bottom) = logical_line_row_bounds(snapshot, cursor_row);
    let top_row = raw_top.max(usize::from(region.box_top));
    let bottom_row = raw_bottom.min(usize::from(region.box_bottom));
    if target_row < top_row || target_row > bottom_row {
        return None;
    }

    let target_span = region.row_span(target.row)?;
    let clamped_target_col = if region.layer == PromptRegionLayer::TuiPromptBox {
        target.col.clamp(target_span.min_col, target_span.max_col)
    } else {
        target.col
    };
    let cursor_point = snap_logical_line_point(snapshot, cursor.point, bottom_row)?;
    let target_point = snap_logical_line_point(
        snapshot,
        TerminalCellPoint {
            col: clamped_target_col,
            row: target.row,
        },
        bottom_row,
    )?;

    let mut flat_cells: Vec<LogicalLineCell> = Vec::new();
    let mut exact_cursor_index: Option<usize> = None;
    let mut exact_target_index: Option<usize> = None;

    for row_idx in top_row..=bottom_row {
        let Some(row_cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        let (col_start, col_end) = if region.layer == PromptRegionLayer::TuiPromptBox {
            let Some(span) = region.row_span(row_u16) else {
                continue;
            };
            let Some(last_col) = row_cells.len().checked_sub(1) else {
                continue;
            };
            (
                usize::from(span.min_col),
                usize::from(span.max_col).min(last_col),
            )
        } else {
            let Some(last_col) = row_cells.len().checked_sub(1) else {
                continue;
            };
            (0, last_col)
        };

        for col_idx in col_start..=col_end {
            let Some(cell) = row_cells.get(col_idx) else {
                continue;
            };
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
            flat_cells.push(LogicalLineCell {
                point: cell_point,
                is_blank: is_blank_cell(snapshot, cell),
                semantic: cell.semantic_content,
            });
            if cell_point == cursor_point {
                exact_cursor_index = Some(current_index);
            }
            if cell_point == target_point {
                exact_target_index = Some(current_index);
            }
        }
    }

    let last_flat_idx = flat_cells.len().checked_sub(1)?;
    let cursor_cell_index =
        resolve_flat_index(&flat_cells, cursor_point, exact_cursor_index, last_flat_idx);
    let target_index =
        resolve_flat_index(&flat_cells, target_point, exact_target_index, last_flat_idx);
    let effective_pending_wrap =
        matches!(cursor.source, CursorSource::Hardware) && context.cursor_pending_wrap;
    let cursor_pos = if effective_pending_wrap && cursor_cell_index == last_flat_idx {
        cursor_cell_index.checked_add(1)?
    } else {
        cursor_cell_index
    };

    let (min_index, max_index) = if region.layer == PromptRegionLayer::TuiPromptBox {
        let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
        (
            0,
            max_editable_index(last_non_blank, cursor_pos, last_flat_idx),
        )
    } else {
        compute_editable_logical_bounds(&flat_cells, cursor_cell_index, cursor_pos, last_flat_idx)
    };

    let clamped_target = target_index.clamp(min_index, max_index);
    if clamped_target == cursor_pos {
        return None;
    }

    let (steps, direction_code) = if clamped_target < cursor_pos {
        (cursor_pos - clamped_target, b'D')
    } else {
        (clamped_target - cursor_pos, b'C')
    };

    let capped_steps = steps.min(MAX_CLICK_CURSOR_ARROW_STEPS);
    Some(repeat_arrow_sequence(
        direction_code,
        capped_steps,
        context.application_cursor_keys,
    ))
}

/// Plans immediate or 2-phase cursor-movement VT bytes for clicking `target` inside `snapshot`.
///
/// Enforces every hard safety gate (`!mouse_tracking_enabled`, `!active_screen_is_alternate`,
/// `viewport_is_active`), never emits `Up`/`Down` across terminal soft-wraps (`meta.wrapped == true`),
/// never emits `Up` from `box_top` or `Down` from `box_bottom`, and returns `None` when no movement is safe.
#[allow(clippy::too_many_arguments)]
pub fn plan_click_cursor_move(
    session_id: SessionId,
    snapshot: &TerminalSnapshot,
    target: TerminalCellPoint,
    trigger: ClickCursorTrigger,
    context: ClickCursorContext,
    shell_integration_active: bool,
    cursor_at_prompt: bool,
    now_ms: u64,
) -> Option<ClickCursorPlan> {
    if context.mouse_tracking_enabled
        || context.active_screen_is_alternate
        || !context.viewport_is_active
    {
        return None;
    }

    let target_row_cells = snapshot.row_cells(usize::from(target.row))?;
    if usize::from(target.col) >= target_row_cells.len() {
        return None;
    }

    let region = detect_prompt_region(
        snapshot,
        target.row,
        trigger,
        shell_integration_active,
        cursor_at_prompt,
    )?;
    if !region.contains_point_within_box(target) {
        return None;
    }

    let cursor = locate_effective_cursor(snapshot, &region)?;

    let (logical_top, logical_bottom) =
        logical_line_row_bounds(snapshot, usize::from(cursor.point.row));
    let clamped_logical_top = logical_top.max(usize::from(region.box_top));
    let clamped_logical_bottom = logical_bottom.min(usize::from(region.box_bottom));
    let target_row = usize::from(target.row);

    if target_row >= clamped_logical_top && target_row <= clamped_logical_bottom {
        return plan_horizontal_move_in_region(snapshot, &region, cursor, target, context)
            .map(ClickCursorPlan::Immediate);
    }

    if region.layer == PromptRegionLayer::LogicalLineFallback {
        return None;
    }

    let (direction_code, dy) = if target.row < cursor.point.row {
        if cursor.point.row <= region.box_top {
            return None;
        }
        (b'A', usize::from(cursor.point.row - target.row))
    } else {
        if cursor.point.row >= region.box_bottom {
            return None;
        }
        (b'B', usize::from(target.row - cursor.point.row))
    };

    if dy == 0 || dy > MAX_CLICK_CURSOR_ARROW_STEPS {
        return None;
    }

    let target_row_offset = region.row_offset(target.row)?;
    let initial_bytes = repeat_arrow_sequence(direction_code, dy, context.application_cursor_keys);
    Some(ClickCursorPlan::TwoPhase {
        initial_bytes,
        pending: PendingCursorMove {
            session_id,
            target,
            target_row_offset,
            region_layer: region.layer,
            deadline_ms: now_ms.saturating_add(PENDING_CURSOR_MOVE_TIMEOUT_MS),
            initial_cursor_row: cursor.point.row,
        },
    })
}

/// Resolves Phase 2 of a `PendingCursorMove` after a fresh PTY redraw.
///
/// Re-checks expiry and hard safety gates, re-detects the prompt region, re-locates the cursor,
/// and emits exact horizontal `Left`/`Right` arrows strictly if `cursor.point.row == pending.target.row`
/// (returning `None` to abort cleanly otherwise).
pub fn resolve_pending_cursor_move(
    pending: &PendingCursorMove,
    snapshot: &TerminalSnapshot,
    context: ClickCursorContext,
    now_ms: u64,
) -> Option<Vec<u8>> {
    if now_ms >= pending.deadline_ms
        || context.mouse_tracking_enabled
        || context.active_screen_is_alternate
        || !context.viewport_is_active
    {
        return None;
    }

    let region = match pending.region_layer {
        PromptRegionLayer::Osc133 => detect_osc133_prompt_region(snapshot, pending.target.row)?,
        PromptRegionLayer::TuiPromptBox => detect_tui_prompt_box_at(snapshot, pending.target.row)?,
        PromptRegionLayer::LogicalLineFallback => return None,
    };
    if !region.contains_point_within_box(pending.target) {
        return None;
    }

    let cursor = locate_effective_cursor(snapshot, &region)?;
    if cursor.point.row != pending.target.row {
        return None;
    }

    plan_horizontal_move_in_region(snapshot, &region, cursor, pending.target, context)
}
