use std::cmp::Ordering;

use crate::terminal::{
    TerminalCell, TerminalScrollback, TerminalScrollbackPoint, TerminalSnapshot,
};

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
    pub padding_x_px: f32,
    pub padding_y_px: f32,
    pub cell_width_px: f32,
    pub line_height_px: f32,
    pub cols: u16,
    pub rows: u16,
}

impl TerminalGridGeometry {
    /// Constructs a `TerminalGridGeometry` with identical horizontal and vertical inner padding.
    pub const fn with_uniform_padding(
        bounds_origin_x: f32,
        bounds_origin_y: f32,
        padding_px: f32,
        cell_width_px: f32,
        line_height_px: f32,
        cols: u16,
        rows: u16,
    ) -> Self {
        Self {
            bounds_origin_x,
            bounds_origin_y,
            padding_x_px: padding_px,
            padding_y_px: padding_px,
            cell_width_px,
            line_height_px,
            cols,
            rows,
        }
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

/// Text selection pinned to absolute scrollback rows, so it survives scrolling and new output (Ghostty selection-pin model).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchoredSelection {
    pub anchor: TerminalScrollbackPoint,
    pub focus: TerminalScrollbackPoint,
    pub mode: TerminalSelectionMode,
}

impl AnchoredSelection {
    /// Pins a viewport `selection` to the absolute rows `scrollback` maps it onto.
    pub fn from_viewport(selection: TerminalSelection, scrollback: TerminalScrollback) -> Self {
        Self {
            anchor: scrollback.point_at(selection.anchor),
            focus: scrollback.point_at(selection.focus),
            mode: selection.mode,
        }
    }

    /// Returns a copy with its moving `focus` extended to `point` (Shift+click or drag).
    pub const fn extend_to(self, point: TerminalScrollbackPoint) -> Self {
        Self {
            anchor: self.anchor,
            focus: point,
            mode: self.mode,
        }
    }

    /// Returns `true` once any selected row has been evicted from scrollback.
    pub fn is_evicted(&self, scrollback: TerminalScrollback) -> bool {
        self.anchor.min(self.focus).row < scrollback.first_row
    }

    /// Returns `true` when both endpoints sit inside `snapshot`'s viewport.
    pub fn is_fully_visible(&self, snapshot: &TerminalSnapshot) -> bool {
        viewport_row(snapshot, self.anchor.row).is_some()
            && viewport_row(snapshot, self.focus.row).is_some()
    }

    /// Projects this selection onto `snapshot`'s viewport, clamping endpoints scrolled off either edge.
    ///
    /// Returns `None` when the selection was evicted or lies wholly above or below the viewport.
    pub fn to_viewport(&self, snapshot: &TerminalSnapshot) -> Option<TerminalSelection> {
        if self.is_evicted(snapshot.scrollback) {
            return None;
        }
        let top = snapshot.scrollback.viewport_top;
        let bottom = top.checked_add(u64::try_from(snapshot.row_count()).ok()?)?;
        let (start, end) = (self.anchor.min(self.focus), self.anchor.max(self.focus));
        if end.row < top || start.row >= bottom {
            return None;
        }
        Some(TerminalSelection::new(
            project_point(snapshot, self.anchor)?,
            project_point(snapshot, self.focus)?,
            self.mode,
        ))
    }

    /// Resolves inclusive absolute `(start, end)` copy bounds, expanding word/line mode on visible endpoints.
    ///
    /// Endpoints off-screen keep their pinned cell (line mode widens it to the full row); `None` once evicted.
    /// shortcut: off-screen endpoints skip word expansion, upgrade if word-drag copies across screens look clipped.
    pub fn scrollback_bounds(
        &self,
        snapshot: &TerminalSnapshot,
    ) -> Option<(TerminalScrollbackPoint, TerminalScrollbackPoint)> {
        if self.is_evicted(snapshot.scrollback) {
            return None;
        }
        let last_col = snapshot.cols.checked_sub(1)?;
        let visible = self
            .to_viewport(snapshot)
            .and_then(|viewport| viewport.normalized_bounds(snapshot));
        let pinned = |point: TerminalScrollbackPoint, line_col: u16| TerminalScrollbackPoint {
            row: point.row,
            col: if self.mode == TerminalSelectionMode::Line {
                line_col
            } else {
                point.col.min(last_col)
            },
        };
        let (start, end) = (self.anchor.min(self.focus), self.anchor.max(self.focus));
        let start = match (viewport_row(snapshot, start.row), visible) {
            (Some(_), Some((view_start, _))) => snapshot.scrollback.point_at(view_start),
            _ => pinned(start, 0),
        };
        let end = match (viewport_row(snapshot, end.row), visible) {
            (Some(_), Some((_, view_end))) => snapshot.scrollback.point_at(view_end),
            _ => pinned(end, last_col),
        };
        Some((start, end))
    }
}

impl TerminalScrollback {
    /// Maps viewport `point` to the absolute scrollback cell it shows.
    pub fn point_at(self, point: TerminalCellPoint) -> TerminalScrollbackPoint {
        TerminalScrollbackPoint {
            row: self.viewport_top.saturating_add(u64::from(point.row)),
            col: point.col,
        }
    }
}

/// Returns the viewport row showing absolute `row` in `snapshot`, or `None` when it is off-screen.
fn viewport_row(snapshot: &TerminalSnapshot, row: u64) -> Option<u16> {
    let offset = row.checked_sub(snapshot.scrollback.viewport_top)?;
    let offset = usize::try_from(offset).ok()?;
    if offset >= snapshot.row_count() {
        return None;
    }
    u16::try_from(offset).ok()
}

/// Projects absolute `point` onto `snapshot`'s viewport, clamping rows above to the first cell and rows below to the last.
fn project_point(
    snapshot: &TerminalSnapshot,
    point: TerminalScrollbackPoint,
) -> Option<TerminalCellPoint> {
    if let Some(row) = viewport_row(snapshot, point.row) {
        return Some(TerminalCellPoint {
            col: point.col,
            row,
        });
    }
    if point.row < snapshot.scrollback.viewport_top {
        return Some(TerminalCellPoint { col: 0, row: 0 });
    }
    Some(TerminalCellPoint {
        col: snapshot.cols.checked_sub(1)?,
        row: u16::try_from(snapshot.row_count().checked_sub(1)?).ok()?,
    })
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
        || !geometry.padding_x_px.is_finite()
        || geometry.padding_x_px < 0.0
        || !geometry.padding_y_px.is_finite()
        || geometry.padding_y_px < 0.0
        || !geometry.cell_width_px.is_finite()
        || geometry.cell_width_px <= 0.0
        || !geometry.line_height_px.is_finite()
        || geometry.line_height_px <= 0.0
    {
        return None;
    }

    let rel_x = pixel_x - (geometry.bounds_origin_x + geometry.padding_x_px);
    let rel_y = pixel_y - (geometry.bounds_origin_y + geometry.padding_y_px);

    // `cols` and `rows` are verified > 0 above; convert counts into inclusive max 0-based indices.
    let max_col = geometry.cols.checked_sub(1)?;
    let max_row = geometry.rows.checked_sub(1)?;
    let col = clamp_grid_index((rel_x / geometry.cell_width_px).floor(), max_col);
    let row = clamp_grid_index((rel_y / geometry.line_height_px).floor(), max_row);

    Some(TerminalCellPoint { col, row })
}

/// Smart-detected URL or file path target under a clicked terminal cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartCopyTarget {
    /// Native OSC 8 hyperlink URI or text-detected URL (`https://`, `http://`, `file://`).
    Url(String),
    /// Detected POSIX, home (`~/`), relative (`./`, `../`, `a/b.rs`), or `file.ext:line[:col]` path.
    Path(String),
}

/// Inclusive cell column range covered by a hovered or detected terminal link on one viewport row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalLinkRowSpan {
    pub row: u16,
    pub start_col: u16,
    pub end_col: u16,
}

/// Resolved browser-openable terminal URL paired with its exact viewport cell underline spans.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TerminalLinkSpan {
    pub url: String,
    pub segments: Vec<TerminalLinkRowSpan>,
}

/// Maximum contiguous cells scanned in each direction when expanding an OSC 8 hyperlink span.
const MAX_OSC8_LINK_SCAN_CELLS: usize = 4_096;

/// Maximum ASCII file extension length recognized for path classification (12 covers `.webmanifest`/`.applescript` while rejecting dot-separated identifiers).
const MAX_PATH_EXTENSION_LEN: usize = 12;
/// Minimum slash-separated segments required to classify a relative token as a file path (at least `dir/file`).
const MIN_RELATIVE_PATH_SEGMENTS: usize = 2;
/// Minimum slash-separated segments required to classify an extensionless relative token as a directory path (avoids `yes/no` / `read/write` false positives).
const MIN_EXTENSIONLESS_PATH_SEGMENTS: usize = 3;

/// Returns `true` only for safe browser-openable `http://` or `https://` URLs with a valid host
/// (reg-name or bracketed IPv6, optional numeric port) and no whitespace, control, or shell-unsafe delimiter chars.
pub fn is_safe_openable_url(url: &str) -> bool {
    let Some(rest) = strip_http_scheme_prefix(url) else {
        return false;
    };
    if rest.is_empty()
        || url.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(ch, '"' | '\'' | '`' | '<' | '>' | '\\')
        })
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    is_valid_url_host_port(host_port)
}

/// Validates a URL `host[:port]` authority component (bracketed IPv6 literal or DNS/IPv4 reg-name with optional `u16` port).
fn is_valid_url_host_port(host_port: &str) -> bool {
    if host_port.is_empty() {
        return false;
    }
    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6.is_empty()
            || !ipv6
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() || ch == ':' || ch == '.')
            || !ipv6.contains(':')
        {
            return false;
        }
        return tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    }

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if let Some(port_str) = port
        && (port_str.is_empty() || port_str.parse::<u16>().is_err())
    {
        return false;
    }
    !host.is_empty()
        && host.chars().any(|ch| ch.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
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
    extract_text_for_bounds(snapshot, start, end)
}

/// Extracts the non-blank word/token under `cell` across soft-wrapped rows, returning `None` when
/// `cell` is out of bounds or sits on blank/whitespace/concealed content.
pub fn extract_word_at(snapshot: &TerminalSnapshot, cell: TerminalCellPoint) -> Option<String> {
    if !is_point_in_bounds(snapshot, cell) {
        return None;
    }
    let (start, end) = expand_word_bounds(snapshot, cell)?;
    let text = extract_text_for_bounds(snapshot, start, end);
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Extracts the full soft-wrapped logical line containing `cell.row` with trailing spaces trimmed,
/// returning `None` when `cell.row` is out of bounds or the logical line is blank.
pub fn extract_logical_line_at(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
) -> Option<String> {
    if usize::from(cell.row) >= snapshot.row_meta.len() {
        return None;
    }
    let anchor = TerminalCellPoint {
        col: 0,
        row: cell.row,
    };
    let text = extract_selected_text(
        snapshot,
        &TerminalSelection::new(anchor, anchor, TerminalSelectionMode::Line),
    );
    (!text.is_empty()).then_some(text)
}

/// Resolves the smart copy target under `cell`, preferring a valid native OSC 8 `osc8_hyperlink`
/// before falling back to pure text URL/path extraction on `snapshot`.
pub fn resolve_smart_copy_target(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
    osc8_hyperlink: Option<&str>,
) -> Option<SmartCopyTarget> {
    if let Some(raw_uri) = osc8_hyperlink {
        let trimmed = raw_uri.trim();
        if !trimmed.is_empty()
            && !trimmed
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Some(SmartCopyTarget::Url(trimmed.to_string()));
        }
    }
    extract_smart_target_at(snapshot, cell)
}

/// Extracts a URL (`https://`, `http://`, `file://`) or POSIX/relative/home file path covering `cell`
/// across its soft-wrapped logical line, stripping surrounding punctuation, quotes, and brackets.
pub fn extract_smart_target_at(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
) -> Option<SmartCopyTarget> {
    let (line_text, clicked_byte_offset) = flatten_logical_line_with_offset(snapshot, cell)?;
    let clicked_char = line_text.get(clicked_byte_offset..)?.chars().next()?;
    if clicked_char.is_whitespace() || clicked_char.is_control() {
        return None;
    }

    let (token_start, token_end) = whitespace_token_span(&line_text, clicked_byte_offset);
    let token = line_text.get(token_start..token_end)?;
    let rel_offset = clicked_byte_offset.checked_sub(token_start)?;

    if let Some(url) = extract_url_in_token(token, rel_offset) {
        return Some(SmartCopyTarget::Url(url));
    }

    extract_path_in_token(token, rel_offset).map(SmartCopyTarget::Path)
}

/// Extracts a safe browser-openable `http://`, `https://`, or bare `www.<host>` URL covering `cell`
/// across its soft-wrapped logical line, returning the normalized destination URL and exact per-row
/// inclusive viewport cell spans for underline rendering.
pub fn extract_openable_url_span_at(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
) -> Option<TerminalLinkSpan> {
    let (line_text, clicked_byte_offset, cell_ranges) =
        flatten_logical_line_with_cells(snapshot, cell)?;
    let clicked_char = line_text.get(clicked_byte_offset..)?.chars().next()?;
    if clicked_char.is_whitespace() || clicked_char.is_control() {
        return None;
    }

    let (token_start, token_end) = whitespace_token_span(&line_text, clicked_byte_offset);
    let token = line_text.get(token_start..token_end)?;
    let rel_offset = clicked_byte_offset.checked_sub(token_start)?;
    let matched = extract_url_match_in_token(token, rel_offset, false)?;

    let abs_start = token_start + matched.start;
    let abs_end = token_start + matched.end;
    let mut segments: Vec<TerminalLinkRowSpan> = Vec::new();
    for range in cell_ranges {
        if range.byte_end <= abs_start {
            continue;
        }
        if range.byte_start >= abs_end {
            break;
        }
        push_merged_link_row_span(&mut segments, range.row, range.start_col, range.end_col);
    }

    (!segments.is_empty()).then_some(TerminalLinkSpan {
        url: matched.url,
        segments,
    })
}

/// Resolves a safe browser-openable `http(s)://` link and its exact viewport cell underline spans at `cell`.
///
/// Prefers a native OSC 8 hyperlink reported by `hyperlink_at` (scanning contiguous cells along the
/// soft-wrapped logical line sharing the identical URI, fail-closed on unsafe schemes) before falling
/// back to `extract_openable_url_span_at`.
pub fn resolve_cmd_hover_link<F>(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
    mut hyperlink_at: F,
) -> Option<TerminalLinkSpan>
where
    F: FnMut(u16, u16) -> Option<String>,
{
    let row_index = usize::from(cell.row);
    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, row_index);
    let snapped = snap_logical_line_point(snapshot, cell, bottom_row)?;
    let raw_uri = hyperlink_at(cell.col, cell.row).or_else(|| {
        (snapped != cell)
            .then(|| hyperlink_at(snapped.col, snapped.row))
            .flatten()
    });

    if let Some(raw_uri) = raw_uri {
        let trimmed = raw_uri.trim();
        if !trimmed.is_empty() {
            if !is_safe_openable_url(trimmed) {
                return None;
            }
            let anchor_cells = snapshot.row_cells(usize::from(snapped.row))?;
            let anchor_end_col = wide_cell_end_col(anchor_cells, usize::from(snapped.col));

            let mut left_cells: Vec<(u16, u16, u16)> = Vec::new();
            let mut cursor_row = snapped.row;
            let mut cursor_col = snapped.col;
            for _ in 0..MAX_OSC8_LINK_SCAN_CELLS {
                let Some((prev_row, prev_start, prev_end)) =
                    step_prev_non_spacer_cell(snapshot, top_row, cursor_row, cursor_col)
                else {
                    break;
                };
                let matches_uri = hyperlink_at(prev_start, prev_row)
                    .as_deref()
                    .is_some_and(|uri| uri.trim() == trimmed);
                if !matches_uri {
                    break;
                }
                left_cells.push((prev_row, prev_start, prev_end));
                cursor_row = prev_row;
                cursor_col = prev_start;
            }

            let mut right_cells: Vec<(u16, u16, u16)> = Vec::new();
            let mut cursor_row = snapped.row;
            let mut cursor_end_col = anchor_end_col;
            for _ in 0..MAX_OSC8_LINK_SCAN_CELLS {
                let Some((next_row, next_start, next_end)) =
                    step_next_non_spacer_cell(snapshot, bottom_row, cursor_row, cursor_end_col)
                else {
                    break;
                };
                let matches_uri = hyperlink_at(next_start, next_row)
                    .as_deref()
                    .is_some_and(|uri| uri.trim() == trimmed);
                if !matches_uri {
                    break;
                }
                right_cells.push((next_row, next_start, next_end));
                cursor_row = next_row;
                cursor_end_col = next_end;
            }

            let mut segments: Vec<TerminalLinkRowSpan> = Vec::new();
            for (r, s, e) in left_cells.into_iter().rev() {
                push_merged_link_row_span(&mut segments, r, s, e);
            }
            push_merged_link_row_span(&mut segments, snapped.row, snapped.col, anchor_end_col);
            for (r, s, e) in right_cells {
                push_merged_link_row_span(&mut segments, r, s, e);
            }
            return Some(TerminalLinkSpan {
                url: trimmed.to_string(),
                segments,
            });
        }
    }

    extract_openable_url_span_at(snapshot, cell)
}

/// Extracts clipboard text covering pre-validated inclusive `(start, end)` bounds (`RULE-027`).
fn extract_text_for_bounds(
    snapshot: &TerminalSnapshot,
    start: TerminalCellPoint,
    end: TerminalCellPoint,
) -> String {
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

/// Returns `true` when `point` refers to an existing cell inside `snapshot`.
fn is_point_in_bounds(snapshot: &TerminalSnapshot, point: TerminalCellPoint) -> bool {
    snapshot
        .row_cells(usize::from(point.row))
        .and_then(|cells| cells.get(usize::from(point.col)))
        .is_some()
}

/// Byte range emitted by one visible non-spacer cell while flattening a soft-wrapped logical line.
#[derive(Debug, Clone, Copy)]
struct FlattenedCellRange {
    byte_start: usize,
    byte_end: usize,
    row: u16,
    start_col: u16,
    end_col: u16,
}

/// Flattens the logical soft-wrapped line containing `cell` into a plain UTF-8 string and returns
/// the byte offset corresponding to `cell`, snapping wide-glyph spacers onto their lead cell.
fn flatten_logical_line_with_offset(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
) -> Option<(String, usize)> {
    let (text, offset, _) = flatten_logical_line_with_cells(snapshot, cell)?;
    Some((text, offset))
}

/// Flattens the logical soft-wrapped line containing `cell`, recording exact viewport cell bounds
/// for every emitted UTF-8 byte range while snapping wide-glyph spacers onto their lead cell.
fn flatten_logical_line_with_cells(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
) -> Option<(String, usize, Vec<FlattenedCellRange>)> {
    let row_index = usize::from(cell.row);
    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, row_index);
    let target = snap_logical_line_point(snapshot, cell, bottom_row)?;
    let target_row = usize::from(target.row);
    let target_col = usize::from(target.col);

    let mut text = String::new();
    let mut cell_ranges: Vec<FlattenedCellRange> = Vec::new();
    let mut clicked_offset: Option<usize> = None;

    for r in top_row..=bottom_row {
        let Some(cells) = snapshot.row_cells(r) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(r) else {
            continue;
        };
        for (c, entry) in cells.iter().enumerate() {
            if entry.display_width == 0 {
                continue;
            }
            let Ok(start_col) = u16::try_from(c) else {
                continue;
            };
            let end_col = wide_cell_end_col(cells, c);
            let byte_start = text.len();
            if r == target_row && c == target_col {
                clicked_offset = Some(byte_start);
            }
            snapshot.push_cell_text(entry, &mut text);
            let byte_end = text.len();
            cell_ranges.push(FlattenedCellRange {
                byte_start,
                byte_end,
                row: row_u16,
                start_col,
                end_col,
            });
        }
    }

    clicked_offset.map(|offset| (text, offset, cell_ranges))
}

/// Returns the inclusive end column for a non-spacer cell at `col_index`, extending onto a trailing wide spacer.
fn wide_cell_end_col(cells: &[TerminalCell], col_index: usize) -> u16 {
    let end = if cells
        .get(col_index)
        .is_some_and(|cell| cell.display_width == 2)
        && cells
            .get(col_index + 1)
            .is_some_and(|spacer| spacer.display_width == 0)
    {
        col_index + 1
    } else {
        col_index
    };
    u16::try_from(end).unwrap_or(u16::MAX)
}

/// Appends or merges an inclusive `(row, start_col..=end_col)` span into reading-order `segments`.
fn push_merged_link_row_span(
    segments: &mut Vec<TerminalLinkRowSpan>,
    row: u16,
    start_col: u16,
    end_col: u16,
) {
    if let Some(last) = segments.last_mut()
        && last.row == row
        && start_col <= last.end_col.saturating_add(1)
    {
        last.end_col = last.end_col.max(end_col);
    } else {
        segments.push(TerminalLinkRowSpan {
            row,
            start_col,
            end_col,
        });
    }
}

/// Steps backward to the previous non-spacer cell `(row, start_col, end_col)` within `top_row..=row`.
fn step_prev_non_spacer_cell(
    snapshot: &TerminalSnapshot,
    top_row: usize,
    row: u16,
    col: u16,
) -> Option<(u16, u16, u16)> {
    let mut r = usize::from(row);
    let mut next_col = usize::from(col);
    loop {
        if next_col > 0 {
            next_col -= 1;
        } else if r > top_row {
            r -= 1;
            let cells = snapshot.row_cells(r)?;
            next_col = cells.len().checked_sub(1)?;
        } else {
            return None;
        }
        let cells = snapshot.row_cells(r)?;
        if cells
            .get(next_col)
            .is_some_and(|cell| cell.display_width > 0)
        {
            let row_u16 = u16::try_from(r).ok()?;
            let start_u16 = u16::try_from(next_col).ok()?;
            let end_u16 = wide_cell_end_col(cells, next_col);
            return Some((row_u16, start_u16, end_u16));
        }
    }
}

/// Steps forward to the next non-spacer cell `(row, start_col, end_col)` within `row..=bottom_row`.
fn step_next_non_spacer_cell(
    snapshot: &TerminalSnapshot,
    bottom_row: usize,
    row: u16,
    end_col: u16,
) -> Option<(u16, u16, u16)> {
    let mut r = usize::from(row);
    let mut next_col = usize::from(end_col).checked_add(1)?;
    loop {
        let cells = snapshot.row_cells(r)?;
        while next_col < cells.len() {
            if cells
                .get(next_col)
                .is_some_and(|cell| cell.display_width > 0)
            {
                let row_u16 = u16::try_from(r).ok()?;
                let start_u16 = u16::try_from(next_col).ok()?;
                let end_u16 = wide_cell_end_col(cells, next_col);
                return Some((row_u16, start_u16, end_u16));
            }
            next_col += 1;
        }
        if r < bottom_row {
            r += 1;
            next_col = 0;
        } else {
            return None;
        }
    }
}

/// Finds the contiguous non-whitespace byte span `[start, end)` containing `offset`.
fn whitespace_token_span(line: &str, offset: usize) -> (usize, usize) {
    let start = line
        .get(..offset)
        .and_then(|prefix| {
            prefix
                .char_indices()
                .rev()
                .find(|(_, ch)| ch.is_whitespace() || ch.is_control())
                .map(|(idx, ch)| idx + ch.len_utf8())
        })
        .unwrap_or(0);
    let end = line
        .get(offset..)
        .and_then(|suffix| {
            suffix
                .char_indices()
                .find(|(_, ch)| ch.is_whitespace() || ch.is_control())
                .map(|(idx, _)| offset + idx)
        })
        .unwrap_or(line.len());
    (start, end)
}

/// Kind of URL candidate matched inside a whitespace-delimited terminal token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlCandidateKind {
    ExplicitScheme,
    BareWww,
}

/// Matched URL text and its byte range `[start, end)` within the enclosing whitespace token.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtractedUrlMatch {
    url: String,
    start: usize,
    end: usize,
}

/// Extracts an embedded `https://`, `http://`, `file://`, or bare `www.<host>` URL covering `rel_offset`
/// inside `token`, respecting balanced parentheses/brackets and trimming trailing sentence punctuation.
fn extract_url_in_token(token: &str, rel_offset: usize) -> Option<String> {
    extract_url_match_in_token(token, rel_offset, true).map(|matched| matched.url)
}

/// Extracts a validated URL and its exact byte span `[start, end)` inside `token` covering `rel_offset`.
fn extract_url_match_in_token(
    token: &str,
    rel_offset: usize,
    allow_file_scheme: bool,
) -> Option<ExtractedUrlMatch> {
    let mut search_from = 0usize;
    while search_from <= rel_offset && search_from < token.len() {
        let Some((cand_start, kind)) =
            find_next_url_candidate(token, search_from, allow_file_scheme)
        else {
            break;
        };
        if cand_start > rel_offset {
            break;
        }
        let candidate_slice = token.get(cand_start..)?;
        let raw_end_rel = scan_url_end(candidate_slice);
        let trimmed_raw = trim_trailing_url_punctuation(candidate_slice.get(..raw_end_rel)?);
        let url_end = cand_start + trimmed_raw.len();
        if rel_offset >= cand_start && rel_offset < url_end {
            match kind {
                UrlCandidateKind::ExplicitScheme => {
                    let valid = if allow_file_scheme {
                        is_valid_extracted_url(trimmed_raw)
                    } else {
                        is_safe_openable_url(trimmed_raw)
                    };
                    if valid {
                        return Some(ExtractedUrlMatch {
                            url: trimmed_raw.to_string(),
                            start: cand_start,
                            end: url_end,
                        });
                    }
                }
                UrlCandidateKind::BareWww => {
                    if let Some(normalized) = normalize_bare_www_url(trimmed_raw) {
                        return Some(ExtractedUrlMatch {
                            url: normalized,
                            start: cand_start,
                            end: url_end,
                        });
                    }
                }
            }
        }
        let step = token
            .get(cand_start..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        search_from = cand_start.saturating_add(step);
    }
    None
}

/// Finds the earliest standalone URL candidate (`https://`, `http://`, optional `file://`, or `www.`)
/// at or after `start_from` in `token`, enforcing clean left-side token boundaries.
fn find_next_url_candidate(
    token: &str,
    start_from: usize,
    allow_file_scheme: bool,
) -> Option<(usize, UrlCandidateKind)> {
    let slice = token.get(start_from..)?;
    slice.char_indices().find_map(|(rel_idx, _)| {
        let abs_idx = start_from + rel_idx;
        let tail = token.get(abs_idx..)?;
        let prev_char = token
            .get(..abs_idx)
            .and_then(|prefix| prefix.chars().next_back());

        let starts_scheme = strip_http_scheme_prefix(tail).is_some()
            || (allow_file_scheme && strip_ascii_prefix_ignore_case(tail, "file://").is_some());
        if starts_scheme {
            let valid_boundary = prev_char.is_none_or(|ch| {
                !ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '-' | '.' | '_')
            });
            return valid_boundary.then_some((abs_idx, UrlCandidateKind::ExplicitScheme));
        }

        if strip_ascii_prefix_ignore_case(tail, "www.").is_some() {
            let valid_boundary = prev_char.is_none_or(|ch| {
                !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '-' | '.' | '/' | ':')
            });
            return valid_boundary.then_some((abs_idx, UrlCandidateKind::BareWww));
        }

        None
    })
}

/// Validates a bare `www.<host>...` token and normalizes it to `https://www.<host>...` when safe.
fn normalize_bare_www_url(candidate: &str) -> Option<String> {
    let after_www = strip_ascii_prefix_ignore_case(candidate, "www.")?;
    let authority = after_www.split(['/', '?', '#']).next().unwrap_or("");
    let host_part = authority
        .split_once(':')
        .map_or(authority, |(host, _)| host);
    if !host_part.contains('.') {
        return None;
    }
    let valid_labels = host_part.split('.').all(|label| {
        !label.is_empty()
            && label
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
            && label.chars().any(|ch| ch.is_ascii_alphanumeric())
    });
    if !valid_labels {
        return None;
    }
    let normalized = format!("https://{candidate}");
    is_safe_openable_url(&normalized).then_some(normalized)
}

/// Returns the byte offset of the earliest standalone `https://`, `http://`, or `file://` scheme
/// at or after `start_from`, rejecting mid-word matches such as `nothttp://` or `my_file://`.
pub(crate) fn find_next_url_scheme(token: &str, start_from: usize) -> Option<usize> {
    let slice = token.get(start_from..)?;
    slice.char_indices().find_map(|(rel_idx, _)| {
        let abs_idx = start_from + rel_idx;
        let tail = token.get(abs_idx..)?;
        let starts_scheme = strip_http_scheme_prefix(tail).is_some()
            || strip_ascii_prefix_ignore_case(tail, "file://").is_some();
        if !starts_scheme {
            return None;
        }
        let prev_char = token
            .get(..abs_idx)
            .and_then(|prefix| prefix.chars().next_back());
        let valid_boundary = prev_char
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '-' | '.' | '_'));
        valid_boundary.then_some(abs_idx)
    })
}

/// Scans from the start of a URL scheme to the exclusive end byte offset, stopping at hard URL
/// terminators or unmatched closing brackets/parentheses.
pub(crate) fn scan_url_end(text: &str) -> usize {
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() || ch.is_control() || matches!(ch, '"' | '\'' | '`' | '<' | '>') {
            return idx;
        }
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                if paren_depth == 0 {
                    return idx;
                }
                paren_depth -= 1;
            }
            '[' => bracket_depth += 1,
            ']' => {
                if bracket_depth == 0 {
                    return idx;
                }
                bracket_depth -= 1;
            }
            '{' => brace_depth += 1,
            '}' => {
                if brace_depth == 0 {
                    return idx;
                }
                brace_depth -= 1;
            }
            _ => {}
        }
    }
    text.len()
}

/// Trims trailing sentence punctuation characters that commonly follow a URL in prose or logs.
pub(crate) fn trim_trailing_url_punctuation(url: &str) -> &str {
    url.trim_end_matches(['.', ',', ';', ':', '!', '?'])
}

/// Validates that an extracted `http://`, `https://`, or `file://` URL has a non-empty target.
pub(crate) fn is_valid_extracted_url(url: &str) -> bool {
    if is_safe_openable_url(url) {
        return true;
    }
    if let Some(rest) = strip_ascii_prefix_ignore_case(url, "file://") {
        return !rest.is_empty() && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control());
    }
    false
}

/// Strips an ASCII case-insensitive `https://` or `http://` prefix, returning the remainder.
pub(crate) fn strip_http_scheme_prefix(text: &str) -> Option<&str> {
    strip_ascii_prefix_ignore_case(text, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(text, "http://"))
}

/// Strips an ASCII case-insensitive `prefix` from `text`, returning the remaining tail slice.
pub(crate) fn strip_ascii_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| text.get(prefix.len()..))
        .flatten()
}

/// Extracts a cleaned POSIX, home, relative, or `file.ext:line[:col]` path covering `rel_offset` in `token`.
fn extract_path_in_token(token: &str, rel_offset: usize) -> Option<String> {
    if let Some((lhs, rhs)) = token.split_once('=')
        && !lhs.contains('/')
    {
        let rhs_start = lhs.len() + 1;
        if rel_offset < rhs_start {
            return None;
        }
        return trim_path_wrappers(rhs, rhs_start)
            .filter(|(candidate, start, end)| {
                rel_offset >= *start && rel_offset < *end && is_likely_file_path(candidate)
            })
            .map(|(candidate, _, _)| candidate.to_string());
    }

    trim_path_wrappers(token, 0)
        .filter(|(candidate, start, end)| {
            rel_offset >= *start && rel_offset < *end && is_likely_file_path(candidate)
        })
        .map(|(candidate, _, _)| candidate.to_string())
}

/// Strips surrounding quotes, brackets, and trailing punctuation from `slice`, returning the trimmed
/// slice alongside its absolute `[start, end)` offsets within the parent token.
pub(crate) fn trim_path_wrappers(slice: &str, base_offset: usize) -> Option<(&str, usize, usize)> {
    let mut start = 0usize;
    let mut end = slice.len();

    while let Some(ch) = slice.get(start..end)?.chars().next() {
        if matches!(
            ch,
            '(' | '[' | '{' | '<' | '"' | '\'' | '`' | ',' | ';' | ':'
        ) {
            start += ch.len_utf8();
        } else {
            break;
        }
    }

    while let Some(ch) = slice.get(start..end)?.chars().next_back() {
        if matches!(
            ch,
            ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';' | '!' | '?' | ':' | '.'
        ) {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }

    let trimmed = slice.get(start..end)?;
    if trimmed.is_empty() {
        return None;
    }
    Some((trimmed, base_offset + start, base_offset + end))
}

/// Classifies whether `candidate` is a valid POSIX/home/relative file path or `file.ext:line[:col]` reference.
pub(crate) fn is_likely_file_path(candidate: &str) -> bool {
    if candidate.is_empty()
        || candidate.contains("://")
        || candidate
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }

    let (base_path, has_line_col) = split_path_line_col_suffix(candidate);
    if base_path.is_empty() {
        return false;
    }

    if let Some(rest) = base_path.strip_prefix("~/") {
        return is_valid_path_body(rest);
    }
    if let Some(rest) = base_path.strip_prefix("./") {
        return is_valid_path_body(rest);
    }
    if let Some(rest) = base_path.strip_prefix("../") {
        return is_valid_path_body(rest);
    }
    if let Some(rest) = base_path.strip_prefix('/') {
        return !rest.starts_with('/') && !rest.starts_with('*') && is_valid_path_body(rest);
    }

    if base_path.contains('/') {
        if base_path.contains("//") {
            return false;
        }
        let segments: Vec<&str> = base_path
            .trim_end_matches('/')
            .split('/')
            .filter(|seg| !seg.is_empty())
            .collect();
        if segments.len() < MIN_RELATIVE_PATH_SEGMENTS {
            return false;
        }
        if segments
            .iter()
            .all(|seg| seg.chars().all(|ch| ch.is_ascii_digit()))
        {
            return false;
        }
        if has_line_col {
            return true;
        }
        if let Some(last) = segments.last()
            && has_file_extension(last)
        {
            return true;
        }
        return segments.len() >= MIN_EXTENSIONLESS_PATH_SEGMENTS
            && segments
                .iter()
                .any(|seg| seg.chars().any(char::is_alphabetic));
    }

    has_line_col && has_file_extension(base_path)
}

/// Strips an optional `:line` or `:line:col` numeric suffix from `candidate`, returning `(base_path, had_suffix)`.
pub(crate) fn split_path_line_col_suffix(candidate: &str) -> (&str, bool) {
    let Some((prefix, last)) = candidate.rsplit_once(':') else {
        return (candidate, false);
    };
    if last.is_empty() || !last.chars().all(|ch| ch.is_ascii_digit()) {
        return (candidate, false);
    }
    if let Some((base, line)) = prefix.rsplit_once(':')
        && !line.is_empty()
        && line.chars().all(|ch| ch.is_ascii_digit())
    {
        return (base, true);
    }
    (prefix, true)
}

/// Returns `true` when `segment` has a non-empty alphanumeric filename stem and a short ASCII extension
/// containing at least one letter (preventing `127.0.0.1:8080` or `HTTP/1.1` false positives).
fn has_file_extension(segment: &str) -> bool {
    let Some((stem, ext)) = segment.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= MAX_PATH_EXTENSION_LEN
        && stem.chars().any(char::is_alphanumeric)
        && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        && ext.chars().any(|ch| ch.is_ascii_alphabetic())
}

/// Returns `true` when `body` contains at least one path-bearing alphanumeric, underscore, or dot character.
fn is_valid_path_body(body: &str) -> bool {
    !body.is_empty()
        && body
            .chars()
            .any(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.')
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
