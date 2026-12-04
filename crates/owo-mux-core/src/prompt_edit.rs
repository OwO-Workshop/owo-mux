use crate::domain::SessionId;
use crate::input::{
    ClickCursorContext, ClickCursorTrigger, MAX_CLICK_CURSOR_ARROW_STEPS, repeat_arrow_sequence,
};
use crate::selection::{
    TerminalCellPoint, TerminalSelection, is_blank_cell, logical_line_row_bounds,
    snap_logical_line_point,
};
use crate::terminal::{CellSemanticContent, TerminalCell, TerminalRgb, TerminalSnapshot};

/// Timeout in milliseconds for Phase 2 of a 2-phase closed-loop multi-line cursor move.
/// 200 ms covers local and SSH/tmux PTY redraw round-trips while preventing stale late writes.
pub const PENDING_CURSOR_MOVE_TIMEOUT_MS: u64 = 200;

/// Maximum arrow or backspace (`0x7F`) steps allowed for a single highlight-and-delete operation.
/// Enforced all-or-nothing so selections exceeding this cap are refused rather than half-deleted.
pub const MAX_SELECTION_DELETE_STEPS: usize = 4096;

/// Total monotonic millisecond budget for a 3-phase anchor-verified multi-row selection delete.
/// 2500 ms covers Phase 1 cursor positioning, Phase 2 burst, and Phase 3 convergence across local and remote SSH/tmux PTYs.
pub const SELECTION_DELETE_TIMEOUT_MS: u64 = 2_500;

/// Maximum Phase 3 anchor-convergence iterations allowed within the 2500 ms budget.
/// 16 rounds bounds worst-case redraw churn while comfortably covering multi-paragraph wrap deltas.
const MAX_SELECTION_DELETE_PHASE3_ROUNDS: usize = 16;

/// Quiescence settle delay in milliseconds before Phase 3 emits follow-up `0x7F` bytes when a redraw
/// accounts for fewer visible deletes than `last_burst_len`, preventing mid-burst partial-frame double-deletes.
const PHASE3_QUIESCENCE_SETTLE_MS: u64 = 25;

/// ASCII Delete byte (`DEL`, `0x7F`) sent to erase one grapheme backward in shells and TUI composers.
const ASCII_DEL: u8 = 0x7F;

/// Substring markers identifying collapsed paste or image chips whose rendered width differs from backing buffer length.
const COLLAPSED_CHIP_MARKERS: [&str; 2] = ["[Pasted text #", "[Image #"];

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
    detect_active_prompt_region_for_layer(snapshot, PromptRegionLayer::Osc133).or_else(|| {
        detect_active_prompt_region_for_layer(snapshot, PromptRegionLayer::TuiPromptBox)
    })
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

/// Computes the upper editable cursor index from `last_non_blank`, clamped at `upper_limit` yet never below `cursor_pos`.
fn max_editable_index(
    last_non_blank: Option<usize>,
    cursor_pos: usize,
    upper_limit: usize,
) -> usize {
    last_non_blank.map_or(cursor_pos, |idx| {
        idx.saturating_add(1).min(upper_limit).max(cursor_pos)
    })
}

/// Computes `[min_index, max_index]` editable cursor bounds honoring OSC 133 `Input`/`Prompt`, trailing blanks, and `upper_limit`.
fn compute_editable_logical_bounds(
    flat_cells: &[LogicalLineCell],
    cursor_cell_index: usize,
    cursor_pos: usize,
    last_flat_idx: usize,
    upper_limit: usize,
) -> (usize, usize) {
    if let Some(first_input) = flat_cells
        .iter()
        .position(|cell| cell.semantic == CellSemanticContent::Input)
    {
        let min_index = first_input.min(cursor_pos);
        let last_non_blank_input = flat_cells
            .iter()
            .rposition(|cell| cell.semantic == CellSemanticContent::Input && !cell.is_blank);
        let max_index = max_editable_index(last_non_blank_input, cursor_pos, upper_limit);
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
        let max_index = max_editable_index(last_non_blank, cursor_pos, upper_limit);
        return (min_index, max_index);
    }

    let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
    let max_index = max_editable_index(last_non_blank, cursor_pos, upper_limit);
    (0, max_index)
}

/// Flattens non-spacer cells across `top_row..=bottom_row` inside `region` and resolves the cursor's logical position (`RULE-027`).
fn flatten_logical_line_cells(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    top_row: usize,
    bottom_row: usize,
    cursor_pending_wrap: bool,
) -> Option<(Vec<LogicalLineCell>, usize, usize)> {
    let cursor_point = snap_logical_line_point(snapshot, cursor.point, bottom_row)?;
    let mut flat_cells: Vec<LogicalLineCell> = Vec::new();
    let mut exact_cursor_index: Option<usize> = None;

    for row_idx in top_row..=bottom_row {
        let Some(row_cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        let Some(last_col) = row_cells.len().checked_sub(1) else {
            continue;
        };
        let (col_start, col_end) = if region.layer == PromptRegionLayer::TuiPromptBox {
            let Some(span) = region.row_span(row_u16) else {
                continue;
            };
            (
                usize::from(span.min_col),
                usize::from(span.max_col).min(last_col),
            )
        } else {
            (0, last_col)
        };
        if col_start > col_end {
            continue;
        }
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
        }
    }

    let last_flat_idx = flat_cells.len().checked_sub(1)?;
    let cursor_cell_index =
        resolve_flat_index(&flat_cells, cursor_point, exact_cursor_index, last_flat_idx);
    let effective_pending_wrap =
        matches!(cursor.source, CursorSource::Hardware) && cursor_pending_wrap;
    let cursor_pos = if effective_pending_wrap && cursor_cell_index == last_flat_idx {
        cursor_cell_index.checked_add(1)?
    } else {
        cursor_cell_index
    };
    Some((flat_cells, cursor_cell_index, cursor_pos))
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
    let target_point = snap_logical_line_point(
        snapshot,
        TerminalCellPoint {
            col: clamped_target_col,
            row: target.row,
        },
        bottom_row,
    )?;

    let (flat_cells, cursor_cell_index, cursor_pos) = flatten_logical_line_cells(
        snapshot,
        region,
        cursor,
        top_row,
        bottom_row,
        context.cursor_pending_wrap,
    )?;
    let last_flat_idx = flat_cells.len().checked_sub(1)?;
    let target_index = resolve_flat_index(&flat_cells, target_point, None, last_flat_idx);

    let (min_index, max_index) = if region.layer == PromptRegionLayer::TuiPromptBox {
        let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
        (
            0,
            max_editable_index(last_non_blank, cursor_pos, last_flat_idx),
        )
    } else {
        compute_editable_logical_bounds(
            &flat_cells,
            cursor_cell_index,
            cursor_pos,
            last_flat_idx,
            last_flat_idx,
        )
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

/// Computes safe vertical `Up`/`Down` arrow bytes and step count between `cursor_row` and `target_row` inside `region` (`RULE-027`).
///
/// Refuses to cross any soft-wrapped boundary (`meta.wrapped == true`), never emits `Up` from `box_top`
/// or `Down` from `box_bottom`, and enforces `max_steps` all-or-nothing.
fn plan_vertical_arrows_in_region(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor_row: u16,
    target_row: u16,
    max_steps: usize,
    application_cursor_keys: bool,
) -> Option<(Vec<u8>, usize)> {
    let cursor_row_usize = usize::from(cursor_row);
    let target_row_usize = usize::from(target_row);
    let span_low = cursor_row_usize.min(target_row_usize);
    let span_high = cursor_row_usize.max(target_row_usize);
    if (span_low..span_high).any(|r| snapshot.row_meta(r).is_some_and(|meta| meta.wrapped)) {
        return None;
    }

    let (direction_code, step_count) = if target_row < cursor_row {
        if cursor_row <= region.box_top {
            return None;
        }
        (b'A', usize::from(cursor_row.checked_sub(target_row)?))
    } else {
        if cursor_row >= region.box_bottom {
            return None;
        }
        (b'B', usize::from(target_row.checked_sub(cursor_row)?))
    };

    if step_count == 0 || step_count > max_steps {
        return None;
    }

    Some((
        repeat_arrow_sequence(direction_code, step_count, application_cursor_keys),
        step_count,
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

    let (initial_bytes, _) = plan_vertical_arrows_in_region(
        snapshot,
        &region,
        cursor.point.row,
        target.row,
        MAX_CLICK_CURSOR_ARROW_STEPS,
        context.application_cursor_keys,
    )?;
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

/// Active phase of a 3-phase anchor-verified multi-row selection delete (`MultiRowDeleteJob`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionDeletePhase {
    /// Phase 1a: emitted vertical `Up`/`Down` arrows; waiting for cursor to land on `target_row` relative to `box_top`.
    Phase1VerticalMove,
    /// Phase 1b: emitted horizontal `Left`/`Right` arrows on `target_row`; verifying cursor arrived at `sel_end + 1` before any `0x7F`.
    Phase1VerifyArrival,
    /// Phase 3: emitted conservative `0x7F` burst(s); converging live `prefix_before_cursor` relative to live `box_top` to `anchor_prefix`.
    Phase3Converging,
}

/// Canonical per-row editable grapheme prefix from `region.box_top` up to a cursor or selection boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PromptPrefix {
    /// Editable grapheme strings per viewport row starting at `region.box_top`.
    rows: Vec<Vec<String>>,
}

/// Token stream element used for reflow-tolerant prefix comparison without charging synthetic spaces as deletions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlatPrefixToken<'a> {
    /// Visible cell grapheme from the terminal grid.
    Cell(&'a str),
    /// Synthetic space injected between two non-empty rows when testing word-wrap reflow.
    SyntheticSpace,
    /// Hard empty-line boundary that never reflows across paragraphs.
    HardBreak,
}

impl FlatPrefixToken<'_> {
    /// Returns `true` when two flattened tokens represent the same logical grapheme (allowing a word-wrap `SyntheticSpace` to match a reflowed space cell).
    fn matches(self, other: Self) -> bool {
        match (self, other) {
            (Self::Cell(a), Self::Cell(b)) => a == b,
            (Self::SyntheticSpace, Self::SyntheticSpace)
            | (Self::SyntheticSpace, Self::Cell(" "))
            | (Self::Cell(" "), Self::SyntheticSpace)
            | (Self::HardBreak, Self::HardBreak) => true,
            _ => false,
        }
    }
}

/// Result of comparing a live `prefix_before_cursor` against the invariant `anchor_prefix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefixComparison {
    /// Live prefix matches `anchor_prefix` exactly (or after valid word-wrap reflow).
    Matched,
    /// Live prefix strictly extends `anchor_prefix` by this conservative lower-bound step count.
    Remaining(usize),
    /// Live prefix overshot or diverged from `anchor_prefix`; abort immediately.
    Diverged,
}

/// Closed-loop state for 3-phase anchor-verified multi-row selection deletion inside a Layer 1 or Layer 2 prompt region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiRowDeleteJob {
    /// Session that owns this closed-loop deletion job.
    pub session_id: SessionId,
    /// Prompt region layer (`Osc133` or `TuiPromptBox`) that authorized this multi-row deletion.
    pub region_layer: PromptRegionLayer,
    /// Monotonic millisecond deadline (`armed_at_ms + SELECTION_DELETE_TIMEOUT_MS`) after which the job aborts.
    pub deadline_ms: u64,
    /// Conservative lower-bound visible non-spacer grapheme count emitted in Phase 2 (assumes 0 invisible wrap chars).
    pub n_lower: usize,
    /// Current phase of the 3-phase closed-loop state machine.
    pub phase: SelectionDeletePhase,
    /// Initial VT byte burst to write immediately when arming this job (Phase 1 move or Phase 2 burst if already at `sel_end + 1`).
    pub initial_bytes: Vec<u8>,
    /// Invariant editable prefix from `box_top` to `sel_start` (exclusive) that Phase 3 converges onto.
    anchor_prefix: PromptPrefix,
    /// Expected editable prefix from `box_top` to `sel_end` (inclusive) verifying Phase 1 cursor arrival at `sel_end + 1`.
    target_end_prefix: PromptPrefix,
    /// Row offset (`clamped_end.row - box_top`) of the target end row relative to `box_top`.
    target_row_offset: u16,
    /// Expected column of `sel_end + 1` inside the box, or `None` when `clamped_end` sits at `span.max_col`.
    target_col: Option<u16>,
    /// Cursor `(rel_row, col)` immediately before the latest Phase 1 arrow burst, used to ignore spinner ticks.
    pre_move_cursor_rel: (u16, u16),
    /// Live prefix snapshot observed right before the latest `0x7F` burst, used to detect progress and ignore spinner ticks.
    pre_burst_prefix: Option<PromptPrefix>,
    /// Latest live prefix observed during an incomplete-drain quiescence wait.
    last_observed_prefix: Option<PromptPrefix>,
    /// Monotonic millisecond quiescence deadline before emitting a Phase 3 follow-up after a partial redraw.
    pending_settle_until_ms: Option<u64>,
    /// Number of `0x7F` bytes emitted in the most recent Phase 2 or Phase 3 burst.
    last_burst_len: usize,
    /// Cumulative `0x7F` backspace bytes emitted across Phase 2 and Phase 3.
    total_delete_bytes_sent: usize,
    /// Cumulative arrow + `0x7F` steps emitted across all phases, capped at `MAX_SELECTION_DELETE_STEPS`.
    total_steps_sent: usize,
    /// Count of Phase 3 follow-up convergence rounds emitted so far, capped at `MAX_SELECTION_DELETE_PHASE3_ROUNDS`.
    phase3_rounds: usize,
}

impl MultiRowDeleteJob {
    /// Returns the total count of `0x7F` backspace bytes emitted so far by this job.
    pub const fn total_del_sent(&self) -> usize {
        self.total_delete_bytes_sent
    }

    /// Returns the earliest upcoming monotonic millisecond deadline for either quiescence settle or job timeout.
    pub fn next_deadline_ms(&self) -> u64 {
        match self.pending_settle_until_ms {
            Some(settle_ms) => settle_ms.min(self.deadline_ms),
            None => self.deadline_ms,
        }
    }

    /// Returns `true` when an armed Phase 3 partial-drain quiescence timer has elapsed at `now_ms`.
    pub fn is_settle_due(&self, now_ms: u64) -> bool {
        self.pending_settle_until_ms
            .is_some_and(|settle_ms| now_ms >= settle_ms)
    }

    /// Transitions from Phase 1 into Phase 3 by validating step budgets and emitting the Phase 2 `n_lower × 0x7F` burst (`RULE-027`).
    fn begin_phase2_burst(&mut self, live_prefix: PromptPrefix) -> SelectionDeleteStep {
        let Some(next_total_del) = self.total_delete_bytes_sent.checked_add(self.n_lower) else {
            return SelectionDeleteStep::Abort;
        };
        let Some(next_total_steps) = self.total_steps_sent.checked_add(self.n_lower) else {
            return SelectionDeleteStep::Abort;
        };
        if next_total_del > MAX_SELECTION_DELETE_STEPS
            || next_total_steps > MAX_SELECTION_DELETE_STEPS
        {
            return SelectionDeleteStep::Abort;
        }
        self.phase = SelectionDeletePhase::Phase3Converging;
        self.pre_burst_prefix = Some(live_prefix);
        self.last_observed_prefix = None;
        self.pending_settle_until_ms = None;
        self.last_burst_len = self.n_lower;
        self.total_delete_bytes_sent = next_total_del;
        self.total_steps_sent = next_total_steps;
        SelectionDeleteStep::WriteBytes(vec![ASCII_DEL; self.n_lower])
    }
}

/// Pure output of planning a highlight-and-delete (`Backspace` / `Delete` / `Cmd+X`) operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionDeletePlan {
    /// Single logical line / soft-wrapped atomic move-to-end + exact `N × 0x7F` write.
    Immediate(Vec<u8>),
    /// Multi-row (or cross-row) 3-phase anchor-verified closed-loop job inside a Layer 1 or Layer 2 prompt region.
    ClosedLoop(MultiRowDeleteJob),
}

/// Outcome of advancing a `MultiRowDeleteJob` against a fresh PTY redraw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionDeleteStep {
    /// Emit these VT bytes to the PTY and keep waiting for the next redraw.
    WriteBytes(Vec<u8>),
    /// Unrelated redraw or partial-drain quiescence wait; keep waiting until the next redraw or deadline.
    Waiting,
    /// Live `prefix_before_cursor` converged to invariant `anchor_prefix`; job finished cleanly.
    Complete,
    /// Expired, safety gate tripped, cursor/box lost, Phase 1 arrival mismatched, prefix diverged, or cap exceeded; halt with 0 bytes written.
    Abort,
}

/// Returns `true` when any collapsed paste or image chip inside `region` intersects `target_start_row..=target_end_row`
/// (including chips wrapped across an adjacent row boundary outside `target_start_row..=target_end_row`).
fn region_rows_contain_collapsed_chip(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    target_start_row: u16,
    target_end_row: u16,
) -> bool {
    let mut joined_tight = String::new();
    let mut joined_spaced = String::new();
    let mut target_tight_range: Option<(usize, usize)> = None;
    let mut target_spaced_range: Option<(usize, usize)> = None;

    for row in region.box_top..=region.box_bottom {
        let Some(span) = region.row_span(row) else {
            continue;
        };
        let Some(cells) = snapshot.row_cells(usize::from(row)) else {
            continue;
        };
        let Some(last_col) = cells.len().checked_sub(1) else {
            continue;
        };
        let col_start = usize::from(span.min_col);
        let col_end = usize::from(span.max_col).min(last_col);
        if col_start > col_end {
            continue;
        }
        let mut row_text = String::new();
        for col_idx in col_start..=col_end {
            if let Some(cell) = cells.get(col_idx)
                && cell.display_width > 0
            {
                snapshot.push_cell_text(cell, &mut row_text);
            }
        }
        let trimmed = row_text.trim_end_matches(' ');
        let in_target = row >= target_start_row && row <= target_end_row;
        if in_target
            && COLLAPSED_CHIP_MARKERS
                .iter()
                .any(|marker| trimmed.contains(marker))
        {
            return true;
        }

        let tight_start = joined_tight.len();
        joined_tight.push_str(trimmed);
        let tight_end = joined_tight.len();

        if !joined_spaced.is_empty() && !trimmed.is_empty() {
            joined_spaced.push(' ');
        }
        let spaced_start = joined_spaced.len();
        joined_spaced.push_str(trimmed);
        let spaced_end = joined_spaced.len();

        if in_target {
            target_tight_range = Some(match target_tight_range {
                Some((start, _)) => (start, tight_end),
                None => (tight_start, tight_end),
            });
            target_spaced_range = Some(match target_spaced_range {
                Some((start, _)) => (start, spaced_end),
                None => (spaced_start, spaced_end),
            });
        }
    }

    let chip_intersects = |haystack: &str, range: Option<(usize, usize)>| -> bool {
        let Some((range_start, range_end)) = range else {
            return false;
        };
        if range_start >= range_end {
            return false;
        }
        for marker in COLLAPSED_CHIP_MARKERS {
            let mut search_from = 0usize;
            while let Some(rel_idx) = haystack.get(search_from..).and_then(|s| s.find(marker)) {
                let chip_start = search_from.saturating_add(rel_idx);
                let chip_end = haystack
                    .get(chip_start..)
                    .and_then(|tail| tail.find(']'))
                    .map_or(chip_start.saturating_add(marker.len()), |close_off| {
                        chip_start.saturating_add(close_off).saturating_add(1)
                    });
                if chip_start < range_end && chip_end > range_start {
                    return true;
                }
                search_from = chip_start.saturating_add(marker.len());
            }
        }
        false
    };

    chip_intersects(&joined_tight, target_tight_range)
        || chip_intersects(&joined_spaced, target_spaced_range)
}

/// Returns `true` when `ch` is a recognized leading shell or TUI prompt glyph in Layer 3 fallback lines.
const fn is_fallback_shell_prompt_glyph(ch: char) -> bool {
    matches!(ch, '❯' | '›' | '>' | '$' | '%' | '#')
}

/// Returns the first editable column on a Layer 3 fallback logical line after an optional leading shell prompt glyph (`$ `, `❯ `, `> `, `› `, `% `, `# `).
fn find_shell_fallback_prompt_editable_start(
    snapshot: &TerminalSnapshot,
    row_index: usize,
) -> usize {
    let Some(cells) = snapshot.row_cells(row_index) else {
        return 0;
    };
    let Some(last_col) = cells.len().checked_sub(1) else {
        return 0;
    };
    let search_limit = MAX_PROMPT_PREFIX_SPACES.min(last_col);
    let mut glyph_col: Option<usize> = None;
    for col in 0..=search_limit {
        let Some(cell) = cells.get(col) else {
            break;
        };
        if cell.display_width == 0 {
            continue;
        }
        if is_blank_cell(snapshot, cell) && !cell.style.inverse {
            continue;
        }
        glyph_col = Some(col);
        break;
    }
    let Some(glyph_col) = glyph_col else {
        return 0;
    };
    let Some(glyph_cell) = cells.get(glyph_col) else {
        return 0;
    };
    let Some(ch) = glyph_cell.glyph.inline_char() else {
        return 0;
    };
    if !is_fallback_shell_prompt_glyph(ch) {
        return 0;
    }
    let Some(after_glyph) = glyph_col.checked_add(usize::from(glyph_cell.display_width)) else {
        return 0;
    };
    let Some(next_cell) = cells.get(after_glyph) else {
        return 0;
    };
    if !is_blank_cell(snapshot, next_cell) || next_cell.style.inverse {
        return 0;
    }
    after_glyph.saturating_add(1).min(cells.len())
}

/// Snaps a selection end point backward onto a wide glyph's lead cell on the same row without jumping forward across soft-wrap margins.
fn snap_end_point_backward(
    snapshot: &TerminalSnapshot,
    point: TerminalCellPoint,
) -> Option<TerminalCellPoint> {
    let cells = snapshot.row_cells(usize::from(point.row))?;
    let last_col = cells.len().checked_sub(1)?;
    let col = usize::from(point.col).min(last_col);
    let snapped_col = if cells.get(col).is_some_and(|cell| cell.display_width == 0)
        && col > 0
        && cells
            .get(col - 1)
            .is_some_and(|lead| lead.display_width == 2)
    {
        col - 1
    } else {
        col
    };
    Some(TerminalCellPoint {
        col: u16::try_from(snapped_col).ok()?,
        row: point.row,
    })
}

/// Returns `true` when `row` is the matching top border row (`box_top - 1`) of a Layer 2 `TuiPromptBox`.
fn is_tui_prompt_box_top_border_row(
    snapshot: &TerminalSnapshot,
    row: u16,
    region: &PromptRegion,
) -> bool {
    if region.layer != PromptRegionLayer::TuiPromptBox || region.box_top.checked_sub(1) != Some(row)
    {
        return false;
    }
    let row_index = usize::from(row);
    let outer_left = usize::from(region.outer_left);
    let outer_right = usize::from(region.outer_right);
    match_horizontal_rule_row(snapshot, row_index) == Some((outer_left, outer_right))
        || match_unicode_box_top_border(snapshot, row_index)
            .is_some_and(|(_, left, right)| left == outer_left && right == outer_right)
}

/// Returns `true` when `row` is the matching bottom border row (`box_bottom + 1`) of a Layer 2 `TuiPromptBox`.
fn is_tui_prompt_box_bottom_border_row(
    snapshot: &TerminalSnapshot,
    row: u16,
    region: &PromptRegion,
) -> bool {
    if region.layer != PromptRegionLayer::TuiPromptBox
        || region.box_bottom.checked_add(1) != Some(row)
    {
        return false;
    }
    let row_index = usize::from(row);
    let outer_left = usize::from(region.outer_left);
    let outer_right = usize::from(region.outer_right);
    match_horizontal_rule_row(snapshot, row_index) == Some((outer_left, outer_right))
        || UNICODE_BOX_FAMILIES.iter().any(|&family| {
            matches_unicode_box_bottom_border(snapshot, row_index, family, outer_left, outer_right)
        })
}

/// Resolves the prompt region for a selection, probing `raw_start.row + 1` when `raw_start.row` sits on a `TuiPromptBox` top border.
fn detect_prompt_region_for_selection(
    snapshot: &TerminalSnapshot,
    raw_start: TerminalCellPoint,
    raw_end: TerminalCellPoint,
    shell_state: PromptShellState,
) -> Option<PromptRegion> {
    if let Some(region) = detect_prompt_region(
        snapshot,
        raw_start.row,
        ClickCursorTrigger::PlainClick,
        shell_state,
    ) {
        return Some(region);
    }
    if raw_start.row >= raw_end.row {
        return None;
    }
    let start_idx = usize::from(raw_start.row);
    let is_top_border_candidate = match_horizontal_rule_row(snapshot, start_idx).is_some()
        || match_unicode_box_top_border(snapshot, start_idx).is_some();
    if !is_top_border_candidate {
        return None;
    }
    let next_row = raw_start.row.checked_add(1)?;
    let region = detect_tui_prompt_box_at(snapshot, next_row)?;
    (region.box_top == next_row
        && is_tui_prompt_box_top_border_row(snapshot, raw_start.row, &region))
    .then_some(region)
}

/// Clamps selection endpoints that land on a `TuiPromptBox`'s own top (`box_top - 1`) or bottom (`box_bottom + 1`) border row into `box_top..=box_bottom`.
fn clamp_tui_prompt_box_border_bounds(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    raw_start: TerminalCellPoint,
    raw_end: TerminalCellPoint,
) -> Option<(TerminalCellPoint, TerminalCellPoint)> {
    let effective_start = if is_tui_prompt_box_top_border_row(snapshot, raw_start.row, region) {
        let top_span = region.row_span(region.box_top)?;
        TerminalCellPoint {
            col: top_span.min_col,
            row: region.box_top,
        }
    } else {
        raw_start
    };
    let effective_end = if is_tui_prompt_box_bottom_border_row(snapshot, raw_end.row, region) {
        let bottom_span = region.row_span(region.box_bottom)?;
        TerminalCellPoint {
            col: bottom_span.max_col,
            row: region.box_bottom,
        }
    } else {
        raw_end
    };
    (effective_start <= effective_end).then_some((effective_start, effective_end))
}

/// Returns `true` when any selected cell in `raw_bounds` / `effective_bounds` touches non-blank content outside `region`'s editable contract.
fn selection_touches_non_editable_output(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    raw_bounds: (TerminalCellPoint, TerminalCellPoint),
    effective_bounds: (TerminalCellPoint, TerminalCellPoint),
) -> bool {
    let (raw_start, raw_end) = raw_bounds;
    let (effective_start, effective_end) = effective_bounds;
    if effective_start.row < region.box_top || effective_end.row > region.box_bottom {
        return true;
    }
    for row in effective_start.row..=effective_end.row {
        let Some(cells) = snapshot.row_cells(usize::from(row)) else {
            return true;
        };
        let Some(last_col) = cells.len().checked_sub(1) else {
            return true;
        };
        let sel_start = if row == raw_start.row {
            usize::from(raw_start.col).min(last_col)
        } else {
            0
        };
        let sel_end = if row == raw_end.row {
            usize::from(raw_end.col).min(last_col)
        } else {
            last_col
        };
        if sel_start > sel_end {
            continue;
        }
        match region.layer {
            PromptRegionLayer::TuiPromptBox => {
                let outer_left = usize::from(region.outer_left);
                let outer_right = usize::from(region.outer_right);
                for col_idx in sel_start..=sel_end {
                    if (col_idx < outer_left || col_idx > outer_right)
                        && let Some(cell) = cells.get(col_idx)
                        && cell.display_width > 0
                        && !is_blank_cell(snapshot, cell)
                    {
                        return true;
                    }
                }
            }
            PromptRegionLayer::Osc133 => {
                for col_idx in sel_start..=sel_end {
                    if let Some(cell) = cells.get(col_idx)
                        && cell.display_width > 0
                        && !is_blank_cell(snapshot, cell)
                        && cell.semantic_content == CellSemanticContent::Output
                    {
                        return true;
                    }
                }
            }
            PromptRegionLayer::LogicalLineFallback => {}
        }
    }
    false
}

/// Extracts the canonical `PromptPrefix` from `region.box_top` up to `boundary` (`exclusive` or `inclusive`).
fn extract_prompt_prefix(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    boundary: TerminalCellPoint,
    boundary_inclusive: bool,
) -> Option<PromptPrefix> {
    if !region.contains_row(boundary.row) {
        return None;
    }
    let row_count = usize::from(boundary.row.checked_sub(region.box_top)?).checked_add(1)?;
    let mut rows = Vec::with_capacity(row_count);
    for row in region.box_top..=boundary.row {
        let span = region.row_span(row)?;
        let cells = snapshot.row_cells(usize::from(row))?;
        let last_col = cells.len().checked_sub(1)?;
        let col_start = usize::from(span.min_col);
        let col_end = usize::from(span.max_col).min(last_col);
        let mut row_graphemes: Vec<String> = Vec::new();
        if col_start <= col_end {
            let boundary_col = usize::from(boundary.col);
            let limit_end = if row < boundary.row {
                col_end
            } else if boundary_inclusive {
                boundary_col.min(col_end)
            } else {
                match boundary_col.checked_sub(1) {
                    Some(prev) => prev.min(col_end),
                    None => {
                        rows.push(row_graphemes);
                        continue;
                    }
                }
            };
            if col_start <= limit_end {
                for col_idx in col_start..=limit_end {
                    if let Some(cell) = cells.get(col_idx)
                        && cell.display_width > 0
                    {
                        let mut text = String::new();
                        snapshot.push_cell_text(cell, &mut text);
                        row_graphemes.push(text);
                    }
                }
            }
            if row < boundary.row {
                while row_graphemes.last().is_some_and(|g| g == " ") {
                    row_graphemes.pop();
                }
            }
        }
        rows.push(row_graphemes);
    }
    Some(PromptPrefix { rows })
}

/// Extracts the live `PromptPrefix` strictly before `cursor` (accounting for hardware `pending_wrap` only at the rightmost cell).
fn extract_live_cursor_prefix(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    cursor_pending_wrap: bool,
) -> Option<PromptPrefix> {
    let at_right_edge = if matches!(cursor.source, CursorSource::Hardware) && cursor_pending_wrap {
        let span = region.row_span(cursor.point.row)?;
        let cells = snapshot.row_cells(usize::from(cursor.point.row))?;
        let last_col = cells.len().checked_sub(1)?;
        let right_edge = usize::from(span.max_col).min(last_col);
        let cursor_col = usize::from(cursor.point.col);
        let width = cells
            .get(cursor_col)
            .map_or(1usize, |cell| usize::from(cell.display_width.max(1)));
        cursor_col.saturating_add(width) > right_edge
    } else {
        false
    };
    extract_prompt_prefix(snapshot, region, cursor.point, at_right_edge)
}

/// Counts visible graphemes across all rows of `prefix`.
fn prefix_grapheme_count(prefix: &PromptPrefix) -> usize {
    prefix.rows.iter().map(Vec::len).sum()
}

/// Counts non-trailing-space visible graphemes across all rows of `prefix`.
fn prefix_trimmed_grapheme_count(prefix: &PromptPrefix) -> usize {
    prefix
        .rows
        .iter()
        .map(|row| {
            let mut end = row.len();
            while end > 0 && row[end - 1] == " " {
                end -= 1;
            }
            end
        })
        .sum()
}

/// Monotonic size measure `(rows + graphemes, utf8_bytes)` used when row count stays constant across a Phase 3 tick.
fn prefix_measure(prefix: &PromptPrefix) -> (usize, usize) {
    let graphemes = prefix_grapheme_count(prefix);
    let bytes: usize = prefix
        .rows
        .iter()
        .flat_map(|row| row.iter())
        .map(String::len)
        .sum();
    (graphemes.saturating_add(prefix.rows.len()), bytes)
}

/// Returns `true` when `live` strictly progressed toward `anchor` compared to `previous` without growing or inserting text.
///
/// Handles the case where deleting a newline exposes previously-trimmed trailing spaces on the new boundary row.
fn prefix_strictly_progressed(live: &PromptPrefix, previous: &PromptPrefix) -> bool {
    if live.rows.len() > previous.rows.len() {
        return false;
    }
    if live.rows.len() < previous.rows.len() {
        return prefix_trimmed_grapheme_count(live) <= prefix_trimmed_grapheme_count(previous);
    }
    prefix_measure(live) < prefix_measure(previous)
}

/// Flattens `rows` into typed tokens for reflow-tolerant comparison while preserving hard empty-line boundaries
/// and treating a trailing empty final row after a non-empty row as a wrap boundary rather than a hard blank line.
fn flatten_prefix_rows(
    rows: &[Vec<String>],
    insert_space_between_non_empty: bool,
) -> Vec<FlatPrefixToken<'_>> {
    let mut flat: Vec<FlatPrefixToken<'_>> = Vec::new();
    let last_idx = rows.len().saturating_sub(1);
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            let prev = &rows[idx - 1];
            let is_trailing_empty_final = idx == last_idx && row.is_empty() && !prev.is_empty();
            if is_trailing_empty_final {
                if insert_space_between_non_empty && prev.last().map(String::as_str) != Some(" ") {
                    flat.push(FlatPrefixToken::SyntheticSpace);
                }
            } else if prev.is_empty() || row.is_empty() {
                flat.push(FlatPrefixToken::HardBreak);
            } else if insert_space_between_non_empty
                && prev.last().map(String::as_str) != Some(" ")
                && row.first().map(String::as_str) != Some(" ")
            {
                flat.push(FlatPrefixToken::SyntheticSpace);
            }
        }
        for grapheme in row {
            flat.push(FlatPrefixToken::Cell(grapheme.as_str()));
        }
    }
    flat
}

/// Compares live `prefix_before_cursor` relative to live `box_top` against invariant `anchor_prefix`.
fn compare_prefix(live: &PromptPrefix, anchor: &PromptPrefix) -> PrefixComparison {
    if live == anchor {
        return PrefixComparison::Matched;
    }
    let Some(last_anchor_idx) = anchor.rows.len().checked_sub(1) else {
        return PrefixComparison::Diverged;
    };

    if live.rows.len() >= anchor.rows.len() {
        let earlier_rows_match = (0..last_anchor_idx).all(|i| live.rows[i] == anchor.rows[i]);
        if earlier_rows_match {
            let live_row = &live.rows[last_anchor_idx];
            let anchor_row = &anchor.rows[last_anchor_idx];
            if live.rows.len() == anchor.rows.len() {
                if live_row.starts_with(anchor_row) {
                    let remaining = live_row.len().saturating_sub(anchor_row.len());
                    return if remaining == 0 {
                        PrefixComparison::Matched
                    } else {
                        PrefixComparison::Remaining(remaining)
                    };
                }
            } else {
                let row_extra = if live_row.starts_with(anchor_row) {
                    Some(live_row.len().saturating_sub(anchor_row.len()))
                } else if live_row.len() < anchor_row.len()
                    && anchor_row.starts_with(live_row)
                    && anchor_row[live_row.len()..].iter().all(|g| g == " ")
                {
                    Some(0)
                } else {
                    None
                };
                if let Some(extra_on_anchor_row) = row_extra {
                    let lower_visible: usize = live.rows[(last_anchor_idx + 1)..]
                        .iter()
                        .map(Vec::len)
                        .sum();
                    let visible_remaining = extra_on_anchor_row.saturating_add(lower_visible);
                    if visible_remaining > 0 {
                        return PrefixComparison::Remaining(visible_remaining);
                    }
                    let extra_empty_rows = live.rows.len().saturating_sub(anchor.rows.len());
                    return PrefixComparison::Remaining(extra_empty_rows);
                }
            }
        }
    }

    if anchor.rows.len() > 1 {
        for insert_space in [true, false] {
            let flat_anchor = flatten_prefix_rows(&anchor.rows, insert_space);
            let flat_live = flatten_prefix_rows(&live.rows, insert_space);
            if flat_live.len() >= flat_anchor.len()
                && flat_anchor
                    .iter()
                    .zip(flat_live.iter())
                    .all(|(a, b)| a.matches(*b))
            {
                let tail = &flat_live[flat_anchor.len()..];
                let remaining_cells = tail
                    .iter()
                    .filter(|tok| matches!(tok, FlatPrefixToken::Cell(_)))
                    .count();
                if remaining_cells > 0 {
                    return PrefixComparison::Remaining(remaining_cells);
                }
                let remaining_breaks = tail
                    .iter()
                    .filter(|tok| matches!(tok, FlatPrefixToken::HardBreak))
                    .count();
                if remaining_breaks > 0 {
                    return PrefixComparison::Remaining(remaining_breaks);
                }
                return PrefixComparison::Matched;
            }
        }
    }

    PrefixComparison::Diverged
}

/// Re-detects the active prompt region matching `expected_layer` and locates its live editing cursor.
fn detect_active_prompt_region_for_layer(
    snapshot: &TerminalSnapshot,
    expected_layer: PromptRegionLayer,
) -> Option<(PromptRegion, EffectiveCursor)> {
    match expected_layer {
        PromptRegionLayer::Osc133 => {
            if !snapshot.cursor.visible {
                return None;
            }
            let region = detect_osc133_prompt_region(snapshot, snapshot.cursor.row)?;
            let cursor = locate_effective_cursor(snapshot, &region)?;
            Some((region, cursor))
        }
        PromptRegionLayer::TuiPromptBox => {
            if snapshot.cursor.visible {
                let region = detect_tui_prompt_box_at(snapshot, snapshot.cursor.row)?;
                let cursor = locate_effective_cursor(snapshot, &region)?;
                return Some((region, cursor));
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
        PromptRegionLayer::LogicalLineFallback => None,
    }
}

/// Returns `true` when `live_prefix` confirms cursor arrival at `sel_end + 1` (including soft-wrapped right-margin ends).
fn live_cursor_matches_target_end(
    job: &MultiRowDeleteJob,
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    live_prefix: &PromptPrefix,
    live_rel_row: u16,
    cursor_col: u16,
) -> bool {
    if live_prefix == &job.target_end_prefix {
        return match job.target_col {
            Some(expected_col) => {
                live_rel_row == job.target_row_offset && cursor_col == expected_col
            }
            None => live_rel_row == job.target_row_offset,
        };
    }
    if job.target_col.is_none()
        && let Some(target_row) = region.box_top.checked_add(job.target_row_offset)
        && snapshot
            .row_meta(usize::from(target_row))
            .is_some_and(|meta| meta.wrapped)
        && live_prefix.rows.len() == job.target_end_prefix.rows.len().saturating_add(1)
        && live_prefix.rows[..job.target_end_prefix.rows.len()] == job.target_end_prefix.rows[..]
        && live_prefix.rows.last().is_some_and(Vec::is_empty)
    {
        return true;
    }
    false
}

/// Computes horizontal `Left`/`Right` arrow bytes and step count on `row` inside `region` from `cursor` to `target_col` (or row end when `None`), enforcing `max_steps` all-or-nothing.
fn plan_single_row_horizontal_arrows_for_delete(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    row: u16,
    target_col: Option<u16>,
    max_steps: usize,
    context: ClickCursorContext,
) -> Option<(Vec<u8>, usize)> {
    if cursor.point.row != row {
        return None;
    }
    let span = region.row_span(row)?;
    let cells = snapshot.row_cells(usize::from(row))?;
    let last_col = cells.len().checked_sub(1)?;
    let col_start = usize::from(span.min_col);
    let col_end = usize::from(span.max_col).min(last_col);
    if col_start > col_end {
        return None;
    }

    let cursor_point = snap_logical_line_point(snapshot, cursor.point, usize::from(row))?;
    let mut flat_cols: Vec<u16> = Vec::new();
    let mut exact_cursor_idx: Option<usize> = None;
    let mut exact_target_idx: Option<usize> = None;
    for col_idx in col_start..=col_end {
        let Some(cell) = cells.get(col_idx) else {
            continue;
        };
        if cell.display_width == 0 {
            continue;
        }
        let Ok(col_u16) = u16::try_from(col_idx) else {
            continue;
        };
        let flat_idx = flat_cols.len();
        flat_cols.push(col_u16);
        if col_u16 == cursor_point.col {
            exact_cursor_idx = Some(flat_idx);
        }
        if target_col == Some(col_u16) {
            exact_target_idx = Some(flat_idx);
        }
    }
    let last_flat_idx = flat_cols.len().checked_sub(1)?;
    let cursor_cell_idx = match exact_cursor_idx {
        Some(idx) => idx,
        None => match flat_cols.binary_search(&cursor_point.col) {
            Ok(idx) => idx,
            Err(ins) => ins.min(last_flat_idx),
        },
    };
    let effective_pending_wrap =
        matches!(cursor.source, CursorSource::Hardware) && context.cursor_pending_wrap;
    let cursor_pos = if effective_pending_wrap && cursor_cell_idx == last_flat_idx {
        cursor_cell_idx.checked_add(1)?
    } else {
        cursor_cell_idx
    };

    let target_pos = match target_col {
        Some(col) => match exact_target_idx {
            Some(idx) => idx,
            None => match flat_cols.binary_search(&col) {
                Ok(idx) => idx,
                Err(ins) => ins,
            },
        },
        None => flat_cols.len(),
    };

    let (steps, direction_code) = if target_pos < cursor_pos {
        (cursor_pos - target_pos, b'D')
    } else {
        (target_pos - cursor_pos, b'C')
    };
    if steps > max_steps {
        return None;
    }
    if steps == 0 {
        return Some((Vec::new(), 0));
    }
    Some((
        repeat_arrow_sequence(direction_code, steps, context.application_cursor_keys),
        steps,
    ))
}

/// Plans atomic single-logical-line selection deletion and returns `(SelectionDeletePlan::Immediate, cut_text)`.
fn plan_single_logical_line_selection_delete(
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    selection_bounds: (TerminalCellPoint, TerminalCellPoint),
    logical_rows: (usize, usize),
    context: ClickCursorContext,
) -> Option<(SelectionDeletePlan, String)> {
    let (raw_start, raw_end) = selection_bounds;
    let (logical_top, logical_bottom) = logical_rows;
    let top_u16 = u16::try_from(logical_top).ok()?;
    let bottom_u16 = u16::try_from(logical_bottom).ok()?;
    if region_rows_contain_collapsed_chip(snapshot, region, top_u16, bottom_u16) {
        return None;
    }

    let snapped_start = snap_logical_line_point(snapshot, raw_start, logical_bottom)?;
    let snapped_end = snap_end_point_backward(snapshot, raw_end)?;
    let (flat_cells, cursor_cell_index, cursor_pos) = flatten_logical_line_cells(
        snapshot,
        region,
        cursor,
        logical_top,
        logical_bottom,
        context.cursor_pending_wrap,
    )?;
    let last_flat_idx = flat_cells.len().checked_sub(1)?;
    let upper_cursor_limit = flat_cells.len();

    let (min_index, max_cursor_index) = match region.layer {
        PromptRegionLayer::TuiPromptBox => {
            let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
            (
                0,
                max_editable_index(last_non_blank, cursor_pos, upper_cursor_limit),
            )
        }
        PromptRegionLayer::Osc133 => compute_editable_logical_bounds(
            &flat_cells,
            cursor_cell_index,
            cursor_pos,
            last_flat_idx,
            upper_cursor_limit,
        ),
        PromptRegionLayer::LogicalLineFallback => {
            let prompt_start_col = find_shell_fallback_prompt_editable_start(snapshot, logical_top);
            let prompt_min_idx = flat_cells
                .iter()
                .position(|cell| {
                    usize::from(cell.point.row) > logical_top
                        || usize::from(cell.point.col) >= prompt_start_col
                })
                .unwrap_or(flat_cells.len())
                .min(cursor_pos);
            let last_non_blank = flat_cells
                .get(prompt_min_idx..)
                .and_then(|slice| slice.iter().rposition(|cell| !cell.is_blank))
                .map(|off| prompt_min_idx.saturating_add(off));
            (
                prompt_min_idx,
                max_editable_index(last_non_blank, cursor_pos, upper_cursor_limit),
            )
        }
    };

    if max_cursor_index <= min_index {
        return None;
    }
    let max_char_index = max_cursor_index.checked_sub(1)?.min(last_flat_idx);

    let sel_start_idx = flat_cells
        .iter()
        .position(|cell| cell.point >= snapped_start)?;
    let sel_end_idx = flat_cells
        .iter()
        .rposition(|cell| cell.point <= snapped_end)?;

    let clamped_start = sel_start_idx.max(min_index);
    let clamped_end = sel_end_idx.min(max_char_index);
    if clamped_start > clamped_end {
        return None;
    }

    let target_cursor_pos = clamped_end.checked_add(1)?;
    let delete_count = clamped_end.checked_sub(clamped_start)?.checked_add(1)?;
    let (arrow_steps, direction_code) = if target_cursor_pos < cursor_pos {
        (cursor_pos - target_cursor_pos, b'D')
    } else {
        (target_cursor_pos - cursor_pos, b'C')
    };

    let total_steps = arrow_steps.checked_add(delete_count)?;
    if total_steps > MAX_SELECTION_DELETE_STEPS {
        return None;
    }

    let mut bytes = if arrow_steps > 0 {
        repeat_arrow_sequence(direction_code, arrow_steps, context.application_cursor_keys)
    } else {
        Vec::new()
    };
    let final_len = bytes.len().checked_add(delete_count)?;
    bytes.resize(final_len, ASCII_DEL);

    let mut cut_text = String::new();
    for entry in &flat_cells[clamped_start..=clamped_end] {
        if let Some(cell) = snapshot
            .row_cells(usize::from(entry.point.row))
            .and_then(|cells| cells.get(usize::from(entry.point.col)))
        {
            snapshot.push_cell_text(cell, &mut cut_text);
        }
    }

    Some((SelectionDeletePlan::Immediate(bytes), cut_text))
}

/// Returns the inclusive editable last column on `row` inside `span` (non-blank, or `cursor.col - 1` when cursor trails spaces on `row`).
fn last_editable_col_on_row(
    snapshot: &TerminalSnapshot,
    span: PromptRowSpan,
    cursor: EffectiveCursor,
) -> Option<u16> {
    let cells = snapshot.row_cells(usize::from(span.row))?;
    let last_col = cells.len().checked_sub(1)?;
    let col_start = usize::from(span.min_col);
    let col_end = usize::from(span.max_col).min(last_col);
    if col_start > col_end {
        return None;
    }
    let last_non_blank = (col_start..=col_end).rev().find(|&c| {
        cells
            .get(c)
            .is_some_and(|cell| cell.display_width > 0 && !is_blank_cell(snapshot, cell))
    });
    let cursor_trailing =
        if cursor.point.row == span.row && usize::from(cursor.point.col) > col_start {
            let prev = usize::from(cursor.point.col).saturating_sub(1).min(col_end);
            Some(prev)
        } else {
            None
        };
    let best = match (last_non_blank, cursor_trailing) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }?;
    u16::try_from(best).ok()
}

/// Plans a 3-phase closed-loop multi-row (or cross-row) selection delete inside a Layer 1 or Layer 2 prompt region.
fn plan_multi_row_selection_delete(
    session_id: SessionId,
    snapshot: &TerminalSnapshot,
    region: &PromptRegion,
    cursor: EffectiveCursor,
    selection_bounds: (TerminalCellPoint, TerminalCellPoint),
    context: ClickCursorContext,
    now_ms: u64,
) -> Option<(SelectionDeletePlan, String)> {
    let (raw_start, raw_end) = selection_bounds;
    if region.layer == PromptRegionLayer::LogicalLineFallback {
        return None;
    }
    let chip_scan_start = raw_start.row.min(cursor.point.row);
    let chip_scan_end = raw_end.row.max(cursor.point.row);
    if region_rows_contain_collapsed_chip(snapshot, region, chip_scan_start, chip_scan_end) {
        return None;
    }

    let start_span = region.row_span(raw_start.row)?;
    let mut start_col = raw_start.col.clamp(start_span.min_col, start_span.max_col);
    if let Some(start_last_editable) = last_editable_col_on_row(snapshot, start_span, cursor) {
        if start_col > start_last_editable {
            let start_row_cells = snapshot.row_cells(usize::from(raw_start.row))?;
            let last_width = u16::from(
                start_row_cells
                    .get(usize::from(start_last_editable))?
                    .display_width
                    .max(1),
            );
            start_col = start_last_editable
                .checked_add(last_width)?
                .min(start_span.max_col.saturating_add(1));
        }
    } else {
        start_col = start_span.min_col;
    }
    let clamped_start = if start_col <= start_span.max_col {
        snap_logical_line_point(
            snapshot,
            TerminalCellPoint {
                col: start_col,
                row: raw_start.row,
            },
            usize::from(raw_start.row),
        )?
    } else {
        TerminalCellPoint {
            col: start_col,
            row: raw_start.row,
        }
    };

    let mut end_row = raw_end.row;
    let mut clamped_end: Option<TerminalCellPoint> = None;
    while end_row >= clamped_start.row {
        let span = region.row_span(end_row)?;
        let row_raw_end_col = if end_row == raw_end.row {
            raw_end.col.min(span.max_col)
        } else {
            span.max_col
        };
        let row_min_col = if end_row == clamped_start.row {
            clamped_start.col
        } else {
            span.min_col
        };
        if let Some(row_last_editable) = last_editable_col_on_row(snapshot, span, cursor) {
            let candidate_col = row_raw_end_col.min(row_last_editable);
            if candidate_col >= row_min_col {
                clamped_end = snap_end_point_backward(
                    snapshot,
                    TerminalCellPoint {
                        col: candidate_col,
                        row: end_row,
                    },
                );
                break;
            }
        }
        let Some(prev_row) = end_row.checked_sub(1) else {
            break;
        };
        end_row = prev_row;
    }

    let clamped_end = clamped_end?;
    if clamped_start > clamped_end {
        return None;
    }

    let box_top_min_col = region
        .row_span(region.box_top)
        .map_or(0usize, |span| usize::from(span.min_col));

    let mut n_lower: usize = 0;
    let mut cut_lines: Vec<String> = Vec::new();
    let mut current_cut_line = String::new();
    for row in clamped_start.row..=clamped_end.row {
        let span = region.row_span(row)?;
        let cells = snapshot.row_cells(usize::from(row))?;
        let last_col = cells.len().checked_sub(1)?;
        let row_col_start = if row == clamped_start.row {
            usize::from(clamped_start.col)
        } else {
            usize::from(span.min_col)
        };
        let joins_next = row < clamped_end.row
            && snapshot
                .row_meta(usize::from(row))
                .is_some_and(|meta| meta.wrapped);
        let row_last_edit = last_editable_col_on_row(snapshot, span, cursor);
        let n_lower_col_end = if row == clamped_end.row {
            Some(usize::from(clamped_end.col).min(last_col))
        } else {
            row_last_edit.map(|last_edit| usize::from(last_edit).min(last_col))
        };
        let cut_col_end = if row == clamped_end.row {
            Some(usize::from(clamped_end.col).min(last_col))
        } else if joins_next {
            Some(usize::from(span.max_col).min(last_col))
        } else {
            row_last_edit.map(|last_edit| usize::from(last_edit).min(last_col))
        };

        let n_lower_col_start = if row > clamped_start.row
            && region.layer == PromptRegionLayer::TuiPromptBox
            && row_col_start < box_top_min_col
        {
            let first_non_blank =
                (row_col_start..=usize::from(span.max_col).min(last_col)).find(|&c| {
                    cells.get(c).is_some_and(|cell| {
                        cell.display_width > 0 && !is_blank_cell(snapshot, cell)
                    })
                });
            first_non_blank.map_or(row_col_start, |first| first.min(box_top_min_col))
        } else {
            row_col_start
        };

        if let Some(col_end) = n_lower_col_end
            && n_lower_col_start <= col_end
        {
            for col_idx in n_lower_col_start..=col_end {
                if let Some(cell) = cells.get(col_idx)
                    && cell.display_width > 0
                {
                    n_lower = n_lower.checked_add(1)?;
                }
            }
        }
        if let Some(col_end) = cut_col_end
            && row_col_start <= col_end
        {
            for col_idx in row_col_start..=col_end {
                if let Some(cell) = cells.get(col_idx)
                    && cell.display_width > 0
                {
                    snapshot.push_cell_text(cell, &mut current_cut_line);
                }
            }
        }
        if !joins_next {
            cut_lines.push(std::mem::take(&mut current_cut_line));
        }
    }

    if n_lower == 0 || n_lower > MAX_SELECTION_DELETE_STEPS {
        return None;
    }

    let end_span = region.row_span(clamped_end.row)?;
    let end_row_cells = snapshot.row_cells(usize::from(clamped_end.row))?;
    let end_cell_width = u16::from(
        end_row_cells
            .get(usize::from(clamped_end.col))?
            .display_width
            .max(1),
    );
    let raw_next_col = clamped_end.col.checked_add(end_cell_width)?;
    let target_col = (raw_next_col <= end_span.max_col).then_some(raw_next_col);
    let target_row_offset = clamped_end.row.checked_sub(region.box_top)?;

    let anchor_prefix = extract_prompt_prefix(snapshot, region, clamped_start, false)?;
    let target_end_prefix = extract_prompt_prefix(snapshot, region, clamped_end, true)?;
    let live_prefix =
        extract_live_cursor_prefix(snapshot, region, cursor, context.cursor_pending_wrap)?;
    let live_rel_row = cursor.point.row.checked_sub(region.box_top)?;

    let deadline_ms = now_ms.saturating_add(SELECTION_DELETE_TIMEOUT_MS);
    let mut job = MultiRowDeleteJob {
        session_id,
        region_layer: region.layer,
        deadline_ms,
        n_lower,
        phase: SelectionDeletePhase::Phase1VerticalMove,
        initial_bytes: Vec::new(),
        anchor_prefix,
        target_end_prefix,
        target_row_offset,
        target_col,
        pre_move_cursor_rel: (live_rel_row, cursor.point.col),
        pre_burst_prefix: None,
        last_observed_prefix: None,
        pending_settle_until_ms: None,
        last_burst_len: 0,
        total_delete_bytes_sent: 0,
        total_steps_sent: 0,
        phase3_rounds: 0,
    };

    if live_cursor_matches_target_end(
        &job,
        snapshot,
        region,
        &live_prefix,
        live_rel_row,
        cursor.point.col,
    ) {
        job.phase = SelectionDeletePhase::Phase3Converging;
        job.initial_bytes = vec![ASCII_DEL; n_lower];
        job.pre_burst_prefix = Some(live_prefix);
        job.last_burst_len = n_lower;
        job.total_delete_bytes_sent = n_lower;
        job.total_steps_sent = n_lower;
    } else if cursor.point.row == clamped_end.row {
        let remaining_step_budget = MAX_SELECTION_DELETE_STEPS.checked_sub(n_lower)?;
        let (horizontal_bytes, step_count) = plan_single_row_horizontal_arrows_for_delete(
            snapshot,
            region,
            cursor,
            clamped_end.row,
            target_col,
            remaining_step_budget,
            context,
        )?;
        if horizontal_bytes.is_empty() {
            return None;
        }
        job.phase = SelectionDeletePhase::Phase1VerifyArrival;
        job.initial_bytes = horizontal_bytes;
        job.total_steps_sent = step_count;
    } else {
        let remaining_step_budget = MAX_SELECTION_DELETE_STEPS.checked_sub(n_lower)?;
        let (vertical_bytes, step_count) = plan_vertical_arrows_in_region(
            snapshot,
            region,
            cursor.point.row,
            clamped_end.row,
            remaining_step_budget,
            context.application_cursor_keys,
        )?;
        job.phase = SelectionDeletePhase::Phase1VerticalMove;
        job.initial_bytes = vertical_bytes;
        job.total_steps_sent = step_count;
    }

    let cut_text = cut_lines.join("\n");
    Some((SelectionDeletePlan::ClosedLoop(job), cut_text))
}

/// Shared planner returning both the `SelectionDeletePlan` and the exact clamped editable text for `Cmd+X` (`RULE-027`).
pub(crate) fn plan_selection_delete_with_text(
    session_id: SessionId,
    snapshot: &TerminalSnapshot,
    selection: &TerminalSelection,
    context: ClickCursorContext,
    shell_state: PromptShellState,
    now_ms: u64,
) -> Option<(SelectionDeletePlan, String)> {
    if context.active_screen_is_alternate || !context.viewport_is_active {
        return None;
    }

    let (raw_start, raw_end) = selection.normalized_bounds(snapshot)?;
    let region = detect_prompt_region_for_selection(snapshot, raw_start, raw_end, shell_state)?;
    if context.mouse_tracking_enabled && region.layer != PromptRegionLayer::TuiPromptBox {
        return None;
    }
    let (effective_start, effective_end) =
        clamp_tui_prompt_box_border_bounds(snapshot, &region, raw_start, raw_end)?;
    if selection_touches_non_editable_output(
        snapshot,
        &region,
        (raw_start, raw_end),
        (effective_start, effective_end),
    ) {
        return None;
    }

    let cursor = locate_effective_cursor(snapshot, &region)?;
    let (raw_logical_top, raw_logical_bottom) =
        logical_line_row_bounds(snapshot, usize::from(cursor.point.row));
    let logical_top = raw_logical_top.max(usize::from(region.box_top));
    let logical_bottom = raw_logical_bottom.min(usize::from(region.box_bottom));
    let start_row = usize::from(effective_start.row);
    let end_row = usize::from(effective_end.row);

    if start_row >= logical_top && end_row <= logical_bottom {
        return plan_single_logical_line_selection_delete(
            snapshot,
            &region,
            cursor,
            (effective_start, effective_end),
            (logical_top, logical_bottom),
            context,
        );
    }

    plan_multi_row_selection_delete(
        session_id,
        snapshot,
        &region,
        cursor,
        (effective_start, effective_end),
        context,
        now_ms,
    )
}

/// Plans an atomic single-line (`Immediate`) or 3-phase anchor-verified multi-row (`ClosedLoop`) deletion for `selection`.
///
/// Enforces every hard safety gate (`!active_screen_is_alternate`, `viewport_is_active`,
/// `!mouse_tracking_enabled` except verified normal-screen `TuiPromptBox` composers, editable prompt
/// region bounds with prompt-box border clamping, collapsed paste/image chip refusal, and
/// all-or-nothing `MAX_SELECTION_DELETE_STEPS = 4096` cap), returning `None` whenever deletion is unsafe.
pub fn plan_selection_delete(
    session_id: SessionId,
    snapshot: &TerminalSnapshot,
    selection: &TerminalSelection,
    context: ClickCursorContext,
    shell_state: PromptShellState,
    now_ms: u64,
) -> Option<SelectionDeletePlan> {
    plan_selection_delete_with_text(
        session_id,
        snapshot,
        selection,
        context,
        shell_state,
        now_ms,
    )
    .map(|(plan, _)| plan)
}

/// Advances an in-flight `MultiRowDeleteJob` against `snapshot` across Phase 1 arrival verification,
/// Phase 2 conservative `n_lower × 0x7F` emission, and Phase 3 live `anchor_prefix` convergence.
pub fn advance_selection_delete(
    job: &mut MultiRowDeleteJob,
    snapshot: &TerminalSnapshot,
    context: ClickCursorContext,
    now_ms: u64,
) -> SelectionDeleteStep {
    if now_ms >= job.deadline_ms
        || context.active_screen_is_alternate
        || !context.viewport_is_active
        || (context.mouse_tracking_enabled && job.region_layer != PromptRegionLayer::TuiPromptBox)
    {
        return SelectionDeleteStep::Abort;
    }

    let Some((region, cursor)) = detect_active_prompt_region_for_layer(snapshot, job.region_layer)
    else {
        return SelectionDeleteStep::Abort;
    };
    let Some(live_rel_row) = cursor.point.row.checked_sub(region.box_top) else {
        return SelectionDeleteStep::Abort;
    };
    let Some(live_prefix) =
        extract_live_cursor_prefix(snapshot, &region, cursor, context.cursor_pending_wrap)
    else {
        return SelectionDeleteStep::Abort;
    };

    match job.phase {
        SelectionDeletePhase::Phase1VerticalMove => {
            if live_rel_row != job.target_row_offset {
                if live_rel_row == job.pre_move_cursor_rel.0 {
                    return SelectionDeleteStep::Waiting;
                }
                return SelectionDeleteStep::Abort;
            }
            if live_cursor_matches_target_end(
                job,
                snapshot,
                &region,
                &live_prefix,
                live_rel_row,
                cursor.point.col,
            ) {
                return job.begin_phase2_burst(live_prefix);
            }
            let Some(remaining_step_budget) = MAX_SELECTION_DELETE_STEPS
                .checked_sub(job.total_steps_sent)
                .and_then(|rem| rem.checked_sub(job.n_lower))
            else {
                return SelectionDeleteStep::Abort;
            };
            let Some((horizontal_bytes, step_count)) = plan_single_row_horizontal_arrows_for_delete(
                snapshot,
                &region,
                cursor,
                cursor.point.row,
                job.target_col,
                remaining_step_budget,
                context,
            ) else {
                return SelectionDeleteStep::Abort;
            };
            if horizontal_bytes.is_empty() {
                return SelectionDeleteStep::Abort;
            }
            let Some(next_total_steps) = job.total_steps_sent.checked_add(step_count) else {
                return SelectionDeleteStep::Abort;
            };
            job.phase = SelectionDeletePhase::Phase1VerifyArrival;
            job.pre_move_cursor_rel = (live_rel_row, cursor.point.col);
            job.total_steps_sent = next_total_steps;
            SelectionDeleteStep::WriteBytes(horizontal_bytes)
        }
        SelectionDeletePhase::Phase1VerifyArrival => {
            if live_cursor_matches_target_end(
                job,
                snapshot,
                &region,
                &live_prefix,
                live_rel_row,
                cursor.point.col,
            ) {
                return job.begin_phase2_burst(live_prefix);
            }
            if (live_rel_row, cursor.point.col) == job.pre_move_cursor_rel {
                return SelectionDeleteStep::Waiting;
            }
            SelectionDeleteStep::Abort
        }
        SelectionDeletePhase::Phase3Converging => {
            match compare_prefix(&live_prefix, &job.anchor_prefix) {
                PrefixComparison::Matched => SelectionDeleteStep::Complete,
                PrefixComparison::Diverged => SelectionDeleteStep::Abort,
                PrefixComparison::Remaining(delta) => {
                    if let Some(prev) = &job.pre_burst_prefix {
                        if &live_prefix == prev {
                            return SelectionDeleteStep::Waiting;
                        }
                        if !prefix_strictly_progressed(&live_prefix, prev) {
                            return SelectionDeleteStep::Abort;
                        }
                        let visible_dropped = prefix_grapheme_count(prev)
                            .saturating_sub(prefix_grapheme_count(&live_prefix));
                        let rows_dropped = prev.rows.len().saturating_sub(live_prefix.rows.len());
                        let accounted_steps = visible_dropped.saturating_add(rows_dropped);
                        if accounted_steps < job.last_burst_len {
                            if job.last_observed_prefix.as_ref() != Some(&live_prefix) {
                                job.last_observed_prefix = Some(live_prefix);
                                job.pending_settle_until_ms = Some(
                                    now_ms
                                        .saturating_add(PHASE3_QUIESCENCE_SETTLE_MS)
                                        .min(job.deadline_ms),
                                );
                                return SelectionDeleteStep::Waiting;
                            }
                            if job
                                .pending_settle_until_ms
                                .is_some_and(|settle_ms| now_ms < settle_ms)
                            {
                                return SelectionDeleteStep::Waiting;
                            }
                        }
                    }
                    if delta == 0 || job.phase3_rounds >= MAX_SELECTION_DELETE_PHASE3_ROUNDS {
                        return SelectionDeleteStep::Abort;
                    }
                    let Some(next_total_del) = job.total_delete_bytes_sent.checked_add(delta)
                    else {
                        return SelectionDeleteStep::Abort;
                    };
                    let Some(next_total_steps) = job.total_steps_sent.checked_add(delta) else {
                        return SelectionDeleteStep::Abort;
                    };
                    if next_total_del > MAX_SELECTION_DELETE_STEPS
                        || next_total_steps > MAX_SELECTION_DELETE_STEPS
                    {
                        return SelectionDeleteStep::Abort;
                    }
                    job.total_delete_bytes_sent = next_total_del;
                    job.total_steps_sent = next_total_steps;
                    job.phase3_rounds += 1;
                    job.last_burst_len = delta;
                    job.pre_burst_prefix = Some(live_prefix);
                    job.last_observed_prefix = None;
                    job.pending_settle_until_ms = None;
                    SelectionDeleteStep::WriteBytes(vec![ASCII_DEL; delta])
                }
            }
        }
    }
}
