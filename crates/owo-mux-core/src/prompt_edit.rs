use crate::input::{
    repeat_arrow_sequence, ClickCursorContext, ClickCursorTrigger, MAX_CLICK_CURSOR_ARROW_STEPS,
};
use crate::selection::{
    is_blank_cell, logical_line_row_bounds, snap_logical_line_point, TerminalCellPoint,
};
use crate::terminal::{CellSemanticContent, TerminalSnapshot};

/// Shell integration state passed into deterministic single-line click-to-cursor planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PromptShellState {
    /// Whether this Session has emitted OSC 133 shell integration markers.
    pub shell_integration_active: bool,
    /// Whether the terminal currently reports the cursor inside an active OSC 133 prompt/input area.
    pub cursor_at_prompt: bool,
}

/// Flattened non-spacer cell entry along a single soft-wrapped logical terminal line.
#[derive(Debug, Clone, Copy)]
struct LogicalLineCell {
    point: TerminalCellPoint,
    is_blank: bool,
    semantic: CellSemanticContent,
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

/// Computes `[min_index, max_index]` editable cursor bounds honoring OSC 133 `Input`/`Prompt` and trailing blanks.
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

    let cursor_row = usize::from(snapshot.cursor.row);
    let cursor_row_cells = snapshot.row_cells(cursor_row)?;
    if usize::from(snapshot.cursor.col) >= cursor_row_cells.len() {
        return None;
    }

    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, cursor_row);
    let target_row = usize::from(target.row);
    if target_row < top_row || target_row > bottom_row {
        return None;
    }

    let cursor_raw = TerminalCellPoint {
        col: snapshot.cursor.col,
        row: snapshot.cursor.row,
    };
    let cursor_point = snap_logical_line_point(snapshot, cursor_raw, bottom_row)?;
    let target_point = snap_logical_line_point(snapshot, target, bottom_row)?;

    let mut flat_cells = Vec::new();
    let mut exact_cursor_index = None;
    for row_idx in top_row..=bottom_row {
        let Some(row_cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        for (col_idx, cell) in row_cells.iter().enumerate() {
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
    let cursor_pos = if context.cursor_pending_wrap && cursor_cell_index == last_flat_idx {
        cursor_cell_index.checked_add(1)?
    } else {
        cursor_cell_index
    };

    let target_index = resolve_flat_index(&flat_cells, target_point, None, last_flat_idx);
    let (min_index, max_index) =
        compute_editable_logical_bounds(&flat_cells, cursor_cell_index, cursor_pos, last_flat_idx);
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

/// Plans deterministic immediate horizontal cursor-movement VT bytes for clicking `target` inside a shell prompt.
///
/// Enforces every hard safety gate (`!mouse_tracking_enabled`, `!active_screen_is_alternate`, `viewport_is_active`,
/// visible hardware cursor) and blocks `PlainClick` while an OSC 133 shell command is actively running.
pub fn plan_shell_click_cursor_bytes(
    snapshot: &TerminalSnapshot,
    target: TerminalCellPoint,
    trigger: ClickCursorTrigger,
    context: ClickCursorContext,
    shell_state: PromptShellState,
) -> Option<Vec<u8>> {
    if trigger == ClickCursorTrigger::PlainClick
        && shell_state.shell_integration_active
        && !shell_state.cursor_at_prompt
    {
        return None;
    }
    plan_logical_line_click_bytes(snapshot, target, context)
}
