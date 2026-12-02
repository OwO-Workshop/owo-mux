use crate::domain::SessionId;
use crate::input::{
    ClickCursorContext, ClickCursorTrigger, MAX_CLICK_CURSOR_ARROW_STEPS, repeat_arrow_sequence,
};
use crate::selection::{
    TerminalCellPoint, is_blank_cell, logical_line_row_bounds, snap_logical_line_point,
};
use crate::terminal::{CellSemanticContent, TerminalCell, TerminalRgb, TerminalSnapshot};

/// Timeout in milliseconds for Phase 2 of a 2-phase closed-loop multi-line cursor move.
/// 200 ms covers local and SSH/tmux PTY redraw round-trips while preventing stale late writes.
pub const PENDING_CURSOR_MOVE_TIMEOUT_MS: u64 = 200;

/// Minimum horizontal width (in columns) required for a rule, Unicode box, or shaded composer block.
/// 6 columns exceeds the 4-column box minimum (`left_border + 2 interior + right_border`) and
/// rejects tiny inline separators or badges from matching as prompt composers.
const MIN_PROMPT_BOX_WIDTH: usize = 6;

/// Maximum leading blank spaces allowed before a prompt glyph (`❯`, `>`, `›`) on `box_top`.
/// 4 columns accommodates typical TUI inner padding (`│ > `, `  › `, `   ❯ `) without matching indented body prose.
const MAX_PROMPT_PREFIX_SPACES: usize = 4;

/// Maximum leading blank shaded padding rows tolerated above the prompt-glyph row in shaded composers.
/// 2 rows covers 1–2 line top padding in Ratatui/Codex composers without matching tall shaded output banners.
const MAX_SHADED_TOP_PADDING_ROWS: usize = 2;

/// Detection tier that produced a `PromptRegion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRegionLayer {
    /// Layer 1: OSC 133 `Input` / `Prompt` semantic shell cells.
    Osc133,
    /// Layer 2: High-confidence TUI prompt box (Unicode box, paired horizontal rules, or shaded composer block with prompt glyph).
    TuiPromptBox,
    /// Layer 3: Same-logical-line fallback (`Option+Click`, active prompt, or shell without OSC 133).
    LogicalLineFallback,
}

/// Shell integration state passed into tiered prompt-region detection and click planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PromptShellState {
    /// Whether this Session has emitted OSC 133 shell integration markers.
    pub shell_integration_active: bool,
    /// Whether the terminal currently reports the cursor inside an active OSC 133 prompt/input area.
    pub cursor_at_prompt: bool,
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
    /// Prompt region layer (`Osc133` or `TuiPromptBox`) that authorized this cross-row move.
    pub region_layer: PromptRegionLayer,
    /// Monotonic millisecond deadline (`armed_at_ms + PENDING_CURSOR_MOVE_TIMEOUT_MS`) after which this move expires.
    pub deadline_ms: u64,
    /// Cursor row before Phase 1 arrows were emitted, used to distinguish pre-move spinner ticks from wrong-row landings.
    pub initial_cursor_row: u16,
}

/// Outcome of evaluating a `PendingCursorMove` against a fresh PTY redraw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingCursorResolution {
    /// Cursor arrived on `pending.target.row`; emit the horizontal `Left`/`Right` bytes (may be empty if already aligned) and finish.
    Complete(Vec<u8>),
    /// Cursor has not yet left `pending.initial_cursor_row` (e.g. an unrelated spinner tick before our arrows processed); keep waiting until `deadline_ms`.
    Waiting,
    /// Expired, safety gate tripped, cursor lost, or cursor landed on an unexpected row; abort immediately with 0 bytes written.
    Abort,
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

/// Flattened non-spacer grapheme cell along a soft-wrapped logical line.
struct LogicalLineCell {
    point: TerminalCellPoint,
    is_blank: bool,
    semantic: CellSemanticContent,
}

/// Matched Unicode box-drawing corner and side glyphs for one border family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BoxBorderFamily {
    /// Top-left corner glyph (e.g. `╭`).
    top_left: char,
    /// Top-right corner glyph (e.g. `╮`).
    top_right: char,
    /// Bottom-left corner glyph (e.g. `╰`).
    bottom_left: char,
    /// Bottom-right corner glyph (e.g. `╯`).
    bottom_right: char,
    /// Vertical side-wall glyph (e.g. `│`).
    vertical: char,
}

/// Validated structural geometry of a detected Layer 2 TUI prompt box.
#[derive(Debug, Clone, Copy)]
struct TuiBoxGeometry {
    /// Inclusive top editable viewport row.
    box_top: usize,
    /// Inclusive bottom editable viewport row.
    box_bottom: usize,
    /// Inclusive outer left column including border/gutter.
    outer_left: usize,
    /// Inclusive outer right column including border.
    outer_right: usize,
    /// Inclusive interior left column excluding border.
    inner_left: usize,
    /// Inclusive interior right column excluding border.
    inner_right: usize,
    /// Inclusive first editable column on `box_top` after the prompt glyph gutter.
    box_top_min_col: usize,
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
    if width < MIN_PROMPT_BOX_WIDTH {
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
/// Treats wide-glyph spacers inside an active `bg` run as transparent continuations, tolerates
/// at most one `style.inverse == true` grapheme bridging or leading an active `bg` span, and
/// never stretches `right_col` onto a trailing non-shaded inverse cell.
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
    let mut pending_leading_inverse: Option<usize> = None;

    for (col_idx, cell) in cells.iter().enumerate() {
        let cell_non_default_bg = cell.style.bg.filter(|&bg| bg != default_bg);
        match (run_start, run_bg, cell_non_default_bg) {
            (Some(start), Some(active_bg), Some(bg)) if bg == active_bg => {
                pending_leading_inverse = None;
                update_best_shaded_span(&mut best, start, col_idx, active_bg, min_width);
            }
            (Some(start), Some(active_bg), None) if cell.display_width == 0 => {
                update_best_shaded_span(&mut best, start, col_idx, active_bg, min_width);
            }
            (Some(_), Some(_), _) if cell.style.inverse && run_inverse_bridges == 0 => {
                run_inverse_bridges += 1;
            }
            (_, _, Some(bg)) => {
                let start = match pending_leading_inverse.take() {
                    Some(inv_col) => {
                        run_inverse_bridges = 1;
                        inv_col
                    }
                    None => {
                        run_inverse_bridges = 0;
                        col_idx
                    }
                };
                run_start = Some(start);
                run_bg = Some(bg);
                update_best_shaded_span(&mut best, start, col_idx, bg, min_width);
            }
            (None, None, None) if cell.style.inverse && cell.display_width > 0 => {
                pending_leading_inverse = Some(col_idx);
            }
            (None, None, None) if cell.display_width == 0 && pending_leading_inverse.is_some() => {}
            _ => {
                run_start = None;
                run_bg = None;
                run_inverse_bridges = 0;
                pending_leading_inverse = if cell.style.inverse && cell.display_width > 0 {
                    Some(col_idx)
                } else {
                    None
                };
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

    let mut remaining_bottom_trim = box_top.saturating_sub(raw_top);
    let mut box_bottom = raw_bottom;
    while remaining_bottom_trim > 0
        && box_bottom > box_top
        && is_span_blank_and_uninverted(snapshot, box_bottom, span_left, span_right)
        && !(snapshot.cursor.visible && usize::from(snapshot.cursor.row) == box_bottom)
    {
        box_bottom -= 1;
        remaining_bottom_trim -= 1;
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

/// Returns `true` when `row_index` starts a fresh shell prompt (a `Prompt` cell appears before any `Input` cell).
///
/// Prevents adjacent no-output shell commands (`cd`, `export`, `mkdir`) from merging into a single OSC 133 region.
fn row_starts_with_osc133_prompt(snapshot: &TerminalSnapshot, row_index: usize) -> bool {
    let Some(cells) = snapshot.row_cells(row_index) else {
        return false;
    };
    let first_prompt = cells
        .iter()
        .position(|cell| cell.semantic_content == CellSemanticContent::Prompt);
    let first_input = cells
        .iter()
        .position(|cell| cell.semantic_content == CellSemanticContent::Input);
    match (first_prompt, first_input) {
        (Some(prompt_col), Some(input_col)) => prompt_col < input_col,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Computes the editable `[min_col, max_col]` span for a single Layer 1 OSC 133 row, excluding leading and trailing `Prompt` cells.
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
        let leading_prompt_end = cells
            .iter()
            .position(|cell| cell.semantic_content != CellSemanticContent::Prompt)
            .unwrap_or(last_col);
        let trailing_prompt = cells
            .get(leading_prompt_end.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic_content == CellSemanticContent::Prompt)
            })
            .map(|offset| leading_prompt_end.saturating_add(1).saturating_add(offset));
        let max_c = trailing_prompt
            .and_then(|col| col.checked_sub(1))
            .unwrap_or(last_col)
            .max(leading_prompt_end);
        (leading_prompt_end, max_c)
    };

    Some(PromptRowSpan {
        row: row_u16,
        min_col: u16::try_from(min_col).ok()?,
        max_col: u16::try_from(max_col).ok()?,
    })
}

/// Detects a Layer 1 OSC 133 prompt region containing `row` and the active visible hardware cursor,
/// stopping at `Prompt` boundaries so back-to-back silent shell commands never merge.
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
    while top > 0
        && !row_starts_with_osc133_prompt(snapshot, top)
        && row_has_osc133_input(snapshot, top - 1)
    {
        let (prev_top, _) = logical_line_row_bounds(snapshot, top - 1);
        top = prev_top;
    }

    let mut bottom = logical_bottom;
    while bottom + 1 < snapshot.row_count()
        && !row_starts_with_osc133_prompt(snapshot, bottom + 1)
        && row_has_osc133_input(snapshot, bottom + 1)
    {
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
    shell_state: PromptShellState,
) -> Option<PromptRegion> {
    let allow_shell_prompt = trigger == ClickCursorTrigger::OptionClick
        || !shell_state.shell_integration_active
        || shell_state.cursor_at_prompt;

    if allow_shell_prompt && let Some(region) = detect_osc133_prompt_region(snapshot, target_row) {
        return Some(region);
    }

    if let Some(region) = detect_tui_prompt_box_at(snapshot, target_row) {
        return Some(region);
    }

    if allow_shell_prompt {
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

/// Locates the active editing cursor inside `region`.
///
/// When `snapshot.cursor.visible == true`, returns `CursorSource::Hardware` only if the snapped hardware
/// cursor falls inside `region` (never falling back to software inverse while a hardware cursor is visible).
/// When `!snapshot.cursor.visible` and `region.layer == PromptRegionLayer::TuiPromptBox`, falls back to a
/// unique single-grapheme `style.inverse == true` cell strictly inside `region`'s interior bounds, refusing
/// if `>= 2` inverse graphemes or multi-cell inverse spans exist.
pub fn locate_effective_cursor(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
) -> Option<EffectiveCursor> {
    if snapshot.cursor.visible {
        let row_cells = snapshot.row_cells(usize::from(snapshot.cursor.row))?;
        if usize::from(snapshot.cursor.col) >= row_cells.len() {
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
        let span = region.row_span(snapped.row)?;
        if region.layer == PromptRegionLayer::TuiPromptBox
            && (snapped.col < span.min_col || snapped.col > span.max_col)
        {
            return None;
        }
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

/// Resolves a snapped cell point into its flattened non-spacer index, falling back to nearest in reading order.
fn resolve_flat_index(
    flat_cells: &[LogicalLineCell],
    point: TerminalCellPoint,
    exact: Option<usize>,
    last_flat_idx: usize,
) -> usize {
    if let Some(index) = exact {
        return index;
    }
    match flat_cells.binary_search_by_key(&point, |cell| cell.point) {
        Ok(index) => index,
        Err(insert_pos) => insert_pos.min(last_flat_idx),
    }
}

/// Computes the inclusive upper editable index from `last_non_blank`, clamped at `last_flat_idx` yet never below `cursor_pos`.
fn max_editable_index(
    last_non_blank: Option<usize>,
    cursor_pos: usize,
    last_flat_idx: usize,
) -> usize {
    last_non_blank.map_or(cursor_pos, |idx| {
        idx.saturating_add(1).min(last_flat_idx).max(cursor_pos)
    })
}

/// Computes inclusive `[min_index, max_index]` editable cursor bounds honoring OSC 133 `Input`/`Prompt` and trailing blanks.
fn compute_editable_logical_bounds(
    flat_cells: &[LogicalLineCell],
    cursor_cell_index: usize,
    cursor_pos: usize,
    last_flat_idx: usize,
) -> (usize, usize) {
    if let Some(first_input) = flat_cells
        .iter()
        .position(|cell| cell.semantic == CellSemanticContent::Input)
    {
        let min_index = first_input.min(cursor_pos);
        let last_non_blank_input = flat_cells
            .iter()
            .rposition(|cell| cell.semantic == CellSemanticContent::Input && !cell.is_blank);
        let max_index = max_editable_index(last_non_blank_input, cursor_pos, last_flat_idx);
        return (min_index, max_index);
    }

    if flat_cells
        .iter()
        .any(|cell| cell.semantic == CellSemanticContent::Prompt)
    {
        let last_prompt_before_cursor = flat_cells.get(..=cursor_cell_index).and_then(|prefix| {
            prefix
                .iter()
                .rposition(|cell| cell.semantic == CellSemanticContent::Prompt)
        });
        let min_index = last_prompt_before_cursor
            .map_or(0, |idx| idx.saturating_add(1).min(last_flat_idx))
            .min(cursor_pos);
        let first_prompt_after_cursor = flat_cells
            .get(cursor_cell_index.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic == CellSemanticContent::Prompt)
            })
            .map(|offset| cursor_cell_index.saturating_add(1).saturating_add(offset));
        let search_end = first_prompt_after_cursor.unwrap_or(flat_cells.len());
        let last_non_blank = flat_cells
            .get(min_index..search_end)
            .and_then(|slice| slice.iter().rposition(|cell| !cell.is_blank))
            .map(|offset| min_index.saturating_add(offset));
        let max_index = max_editable_index(last_non_blank, cursor_pos, last_flat_idx);
        return (min_index, max_index);
    }

    let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
    let max_index = max_editable_index(last_non_blank, cursor_pos, last_flat_idx);
    (0, max_index)
}

/// Computes pure horizontal `Left`/`Right` arrows on the cursor's soft-wrapped logical line within `region` (`RULE-027`).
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

/// Shared same-logical-line horizontal click planner backing `input::plan_click_to_cursor_bytes` (`RULE-027`).
pub(crate) fn plan_logical_line_click_bytes(
    snapshot: &TerminalSnapshot,
    target: TerminalCellPoint,
    context: ClickCursorContext,
) -> Option<Vec<u8>> {
    if context.mouse_tracking_enabled
        || context.active_screen_is_alternate
        || !context.viewport_is_active
        || !snapshot.cursor.visible
    {
        return None;
    }
    let target_row_cells = snapshot.row_cells(usize::from(target.row))?;
    if usize::from(target.col) >= target_row_cells.len() {
        return None;
    }
    let region = detect_logical_line_fallback(snapshot, target.row)?;
    let cursor = locate_effective_cursor(snapshot, &region)?;
    plan_horizontal_move_in_region(snapshot, &region, cursor, target, context)
}

/// Plans immediate or 2-phase cursor-movement VT bytes for clicking `target` inside `snapshot`.
///
/// Enforces every hard safety gate (`!mouse_tracking_enabled`, `!active_screen_is_alternate`,
/// `viewport_is_active`), never emits `Up`/`Down` across terminal soft-wraps (`meta.wrapped == true`),
/// never emits `Up` from `box_top` or `Down` from `box_bottom`, and returns `None` when no movement is safe.
pub fn plan_click_cursor_move(
    session_id: SessionId,
    snapshot: &TerminalSnapshot,
    target: TerminalCellPoint,
    trigger: ClickCursorTrigger,
    context: ClickCursorContext,
    shell_state: PromptShellState,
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

    let region = detect_prompt_region(snapshot, target.row, trigger, shell_state)?;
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

    let cursor_row = usize::from(cursor.point.row);
    let span_low = cursor_row.min(target_row);
    let span_high = cursor_row.max(target_row);
    if (span_low..span_high).any(|r| snapshot.row_meta(r).is_some_and(|meta| meta.wrapped)) {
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

    let initial_bytes = repeat_arrow_sequence(direction_code, dy, context.application_cursor_keys);
    Some(ClickCursorPlan::TwoPhase {
        initial_bytes,
        pending: PendingCursorMove {
            session_id,
            target,
            region_layer: region.layer,
            deadline_ms: now_ms.saturating_add(PENDING_CURSOR_MOVE_TIMEOUT_MS),
            initial_cursor_row: cursor.point.row,
        },
    })
}

/// Evaluates Phase 2 of a `PendingCursorMove` against a fresh PTY redraw.
///
/// Returns `Complete(bytes)` when the re-located cursor landed on `pending.target.row`,
/// `Waiting` when an unrelated redraw arrived before the cursor left `pending.initial_cursor_row`
/// (still inside the 200 ms deadline), or `Abort` on expiry, safety-gate failure, lost cursor,
/// or landing on any unexpected row.
pub fn evaluate_pending_cursor_move(
    pending: &PendingCursorMove,
    snapshot: &TerminalSnapshot,
    context: ClickCursorContext,
    now_ms: u64,
) -> PendingCursorResolution {
    if now_ms >= pending.deadline_ms
        || context.mouse_tracking_enabled
        || context.active_screen_is_alternate
        || !context.viewport_is_active
    {
        return PendingCursorResolution::Abort;
    }

    let region = match pending.region_layer {
        PromptRegionLayer::Osc133 => detect_osc133_prompt_region(snapshot, pending.target.row),
        PromptRegionLayer::TuiPromptBox => detect_tui_prompt_box_at(snapshot, pending.target.row),
        PromptRegionLayer::LogicalLineFallback => None,
    };
    let Some(region) = region else {
        return PendingCursorResolution::Abort;
    };
    if !region.contains_point_within_box(pending.target) {
        return PendingCursorResolution::Abort;
    }

    let Some(cursor) = locate_effective_cursor(snapshot, &region) else {
        return PendingCursorResolution::Abort;
    };
    if cursor.point.row != pending.target.row {
        if cursor.point.row == pending.initial_cursor_row {
            return PendingCursorResolution::Waiting;
        }
        return PendingCursorResolution::Abort;
    }

    let bytes = plan_horizontal_move_in_region(snapshot, &region, cursor, pending.target, context)
        .unwrap_or_default();
    PendingCursorResolution::Complete(bytes)
}

/// Resolves Phase 2 of a `PendingCursorMove` after a fresh PTY redraw, returning horizontal `Left`/`Right`
/// bytes strictly when `cursor.point.row == pending.target.row` and movement is needed.
pub fn resolve_pending_cursor_move(
    pending: &PendingCursorMove,
    snapshot: &TerminalSnapshot,
    context: ClickCursorContext,
    now_ms: u64,
) -> Option<Vec<u8>> {
    match evaluate_pending_cursor_move(pending, snapshot, context, now_ms) {
        PendingCursorResolution::Complete(bytes) if !bytes.is_empty() => Some(bytes),
        PendingCursorResolution::Complete(_)
        | PendingCursorResolution::Waiting
        | PendingCursorResolution::Abort => None,
    }
}
