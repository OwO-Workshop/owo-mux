use code_buddy_core::{
    CoreError, DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG,
    MAX_OSC52_CLIPBOARD_BYTES, OscSignalScanner, TerminalBackend, TerminalCell, TerminalCellStyle,
    TerminalCursor, TerminalEvent, TerminalPalette, TerminalRgb, TerminalRow, TerminalScroll,
    TerminalSize, TerminalSnapshot,
};
use ghostty_vt::render::{CellIterator, RenderState, RowIterator, Snapshot};
use ghostty_vt::screen::CellWide;
use ghostty_vt::style::{RgbColor, Underline};
use ghostty_vt::terminal::{
    ClipboardLocation, ClipboardWrite, Event as GhosttyEvent, Mode, Options, ScrollViewport,
    Terminal,
};

/// Default scrollback memory cap per Session terminal (~10 MB, matching Ghostty defaults).
const DEFAULT_MAX_SCROLLBACK_BYTES: usize = 10 * 1024 * 1024;

/// `TerminalBackend` adapter backed by `libghostty-vt 1.0` (`ghostty-vt`).
pub struct GhosttyTerminalBackend {
    terminal: Terminal,
    render_state: RenderState,
    row_iter: RowIterator,
    cell_iter: CellIterator,
    size: TerminalSize,
    queued_events: Vec<TerminalEvent>,
    signal_scanner: OscSignalScanner,
}

impl GhosttyTerminalBackend {
    /// Creates a new `libghostty-vt` terminal instance sized to `size`.
    pub fn new(size: TerminalSize) -> Result<Self, CoreError> {
        let mut terminal = Terminal::new(Options {
            cols: size.cols(),
            rows: size.rows(),
            max_scrollback: DEFAULT_MAX_SCROLLBACK_BYTES,
        })
        .map_err(|err| CoreError::backend("ghostty terminal init", err.to_string()))?;

        terminal
            .set_default_fg_color(Some(to_ghostty_rgb(DEFAULT_TERMINAL_FG)))
            .map_err(|err| CoreError::backend("ghostty default fg", err.to_string()))?;
        terminal
            .set_default_bg_color(Some(to_ghostty_rgb(DEFAULT_TERMINAL_BG)))
            .map_err(|err| CoreError::backend("ghostty default bg", err.to_string()))?;
        terminal
            .set_default_cursor_color(Some(to_ghostty_rgb(DEFAULT_TERMINAL_CURSOR)))
            .map_err(|err| CoreError::backend("ghostty default cursor", err.to_string()))?;
        terminal
            .resize(
                size.cols(),
                size.rows(),
                size.cell_width_px(),
                size.cell_height_px(),
            )
            .map_err(|err| CoreError::backend("ghostty initial resize", err.to_string()))?;

        let render_state = RenderState::new()
            .map_err(|err| CoreError::backend("ghostty render state init", err.to_string()))?;
        let row_iter = RowIterator::new()
            .map_err(|err| CoreError::backend("ghostty row iterator init", err.to_string()))?;
        let cell_iter = CellIterator::new()
            .map_err(|err| CoreError::backend("ghostty cell iterator init", err.to_string()))?;

        Ok(Self {
            terminal,
            render_state,
            row_iter,
            cell_iter,
            size,
            queued_events: Vec::new(),
            signal_scanner: OscSignalScanner::new(),
        })
    }

    /// Drains queued `libghostty-vt` events and translates non-signal events (title, PTY write, pwd, OSC 52) into `TerminalEvent`s.
    fn collect_terminal_events(&mut self) {
        for event in self.terminal.events() {
            match event {
                GhosttyEvent::TitleChanged(title) => {
                    self.queued_events.push(TerminalEvent::TitleChanged(title));
                }
                GhosttyEvent::PtyWrite(bytes) => {
                    self.queued_events.push(TerminalEvent::PtyWrite(bytes));
                }
                GhosttyEvent::PwdChanged(pwd) => {
                    self.queued_events
                        .push(TerminalEvent::WorkingDirectoryChanged(pwd));
                }
                GhosttyEvent::ClipboardWrite(write) => {
                    if let Some(text) = extract_osc52_clipboard_text(&write) {
                        self.queued_events.push(TerminalEvent::ClipboardWrite(text));
                    }
                }
                // State signals (BEL, OSC 9 / 9;4 / 777 / 133 / 7501) are emitted in exact
                // byte-stream order by `self.signal_scanner` so they never invert against OSC 7501/133.
                GhosttyEvent::Bell
                | GhosttyEvent::DesktopNotification { .. }
                | GhosttyEvent::ProgressReport { .. }
                | GhosttyEvent::RenderHold(_) => {}
            }
        }
    }
}

/// Reads trimmed UTF-8 text lines for viewport rows `[start_row, end_row)` without color or style FFI calls, clamping empty ranges to zero capacity.
fn extract_row_range_text<'a>(
    row_iter: &mut RowIterator,
    cell_iter: &mut CellIterator,
    snapshot: &'a Snapshot<'a>,
    start_row: usize,
    end_row: usize,
) -> Result<Vec<String>, CoreError> {
    let mut lines = Vec::with_capacity(end_row.saturating_sub(start_row));
    let mut row_iteration = row_iter
        .update(snapshot)
        .map_err(|err| CoreError::backend("ghostty tail row iter", err.to_string()))?;
    let mut grapheme_buf = String::new();
    let mut row_index = 0usize;

    while let Some(row) = row_iteration.next() {
        if row_index >= end_row {
            break;
        }
        if row_index < start_row {
            row_index += 1;
            continue;
        }

        let mut line = String::new();
        let mut cell_iteration = cell_iter
            .update(row)
            .map_err(|err| CoreError::backend("ghostty tail cell iter", err.to_string()))?;

        while let Some(cell) = cell_iteration.next() {
            let raw_cell = cell
                .raw_cell()
                .map_err(|err| CoreError::backend("ghostty tail raw cell", err.to_string()))?;
            let wide = raw_cell
                .wide()
                .map_err(|err| CoreError::backend("ghostty tail cell wide", err.to_string()))?;
            if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
                continue;
            }
            grapheme_buf.clear();
            cell.graphemes_utf8(&mut grapheme_buf).map_err(|err| {
                CoreError::backend("ghostty tail cell graphemes", err.to_string())
            })?;
            if grapheme_buf.is_empty() {
                line.push(' ');
            } else {
                line.push_str(&grapheme_buf);
            }
        }

        lines.push(line.trim_end_matches(' ').to_string());
        row_index += 1;
    }

    Ok(lines)
}

impl TerminalBackend for GhosttyTerminalBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        self.terminal.vt_write(bytes);
        self.collect_terminal_events();
        self.signal_scanner.feed(bytes, &mut self.queued_events);
        Ok(())
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
        self.terminal
            .resize(
                size.cols(),
                size.rows(),
                size.cell_width_px(),
                size.cell_height_px(),
            )
            .map_err(|err| CoreError::backend("ghostty resize", err.to_string()))?;
        self.size = size;
        Ok(())
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        let snapshot = self
            .render_state
            .update(&self.terminal)
            .map_err(|err| CoreError::backend("ghostty render update", err.to_string()))?;

        let cols = snapshot
            .cols()
            .map_err(|err| CoreError::backend("ghostty snapshot cols", err.to_string()))?;
        let rows = snapshot
            .rows()
            .map_err(|err| CoreError::backend("ghostty snapshot rows", err.to_string()))?;
        let colors = snapshot
            .colors()
            .map_err(|err| CoreError::backend("ghostty snapshot colors", err.to_string()))?;
        let ghostty_cursor = snapshot
            .cursor()
            .map_err(|err| CoreError::backend("ghostty snapshot cursor", err.to_string()))?;

        let cursor = match ghostty_cursor.viewport {
            Some(viewport) => TerminalCursor {
                col: viewport.x,
                row: viewport.y,
                visible: ghostty_cursor.visible,
            },
            None => TerminalCursor {
                col: 0,
                row: 0,
                visible: false,
            },
        };

        let palette = TerminalPalette {
            default_fg: from_ghostty_rgb(colors.foreground),
            default_bg: from_ghostty_rgb(colors.background),
            cursor: colors.cursor.map(from_ghostty_rgb),
        };

        let mut rows_data = Vec::with_capacity(usize::from(rows));
        let mut row_iteration = self
            .row_iter
            .update(&snapshot)
            .map_err(|err| CoreError::backend("ghostty row iter", err.to_string()))?;

        let mut grapheme_buf = String::new();
        while let Some(row) = row_iteration.next() {
            let wrapped = row
                .raw_row()
                .map_err(|err| CoreError::backend("ghostty raw row", err.to_string()))?
                .is_wrapped()
                .map_err(|err| CoreError::backend("ghostty row wrapped", err.to_string()))?;
            let mut cells = Vec::with_capacity(usize::from(cols));
            let mut cell_iteration = self
                .cell_iter
                .update(row)
                .map_err(|err| CoreError::backend("ghostty cell iter", err.to_string()))?;

            while let Some(cell) = cell_iteration.next() {
                let raw_cell = cell
                    .raw_cell()
                    .map_err(|err| CoreError::backend("ghostty raw cell", err.to_string()))?;
                let wide = raw_cell
                    .wide()
                    .map_err(|err| CoreError::backend("ghostty cell wide", err.to_string()))?;
                let display_width = match wide {
                    CellWide::Narrow => 1,
                    CellWide::Wide => 2,
                    CellWide::SpacerTail | CellWide::SpacerHead => 0,
                };

                grapheme_buf.clear();
                let text = if display_width == 0 {
                    String::new()
                } else {
                    cell.graphemes_utf8(&mut grapheme_buf).map_err(|err| {
                        CoreError::backend("ghostty cell graphemes", err.to_string())
                    })?;
                    // Leave empty/space cells as String::new() to avoid per-cell heap allocation.
                    if grapheme_buf.is_empty() || grapheme_buf == " " {
                        String::new()
                    } else {
                        grapheme_buf.clone()
                    }
                };

                let fg = cell
                    .fg_color()
                    .map_err(|err| CoreError::backend("ghostty cell fg", err.to_string()))?
                    .map(from_ghostty_rgb);
                let bg = cell
                    .bg_color()
                    .map_err(|err| CoreError::backend("ghostty cell bg", err.to_string()))?
                    .map(from_ghostty_rgb);

                let has_styling = cell.has_styling().map_err(|err| {
                    CoreError::backend("ghostty cell has_styling", err.to_string())
                })?;

                let style = if has_styling {
                    let raw_style = cell
                        .style()
                        .map_err(|err| CoreError::backend("ghostty cell style", err.to_string()))?;
                    TerminalCellStyle {
                        fg,
                        bg,
                        bold: raw_style.bold,
                        italic: raw_style.italic,
                        underline: raw_style.underline != Underline::None,
                        inverse: raw_style.inverse,
                        invisible: raw_style.invisible,
                    }
                } else {
                    TerminalCellStyle {
                        fg,
                        bg,
                        ..TerminalCellStyle::default()
                    }
                };

                cells.push(TerminalCell {
                    text,
                    style,
                    display_width,
                });
            }

            rows_data.push(TerminalRow { cells, wrapped });
        }

        snapshot
            .clean()
            .map_err(|err| CoreError::backend("ghostty snapshot clean", err.to_string()))?;

        Ok(TerminalSnapshot {
            cols,
            rows,
            rows_data,
            cursor,
            palette,
        })
    }

    fn is_viewport_at_bottom(&self) -> Result<bool, CoreError> {
        self.terminal
            .is_viewport_active()
            .map_err(|err| CoreError::backend("ghostty viewport active", err.to_string()))
    }

    /// Clamps bottom-tail and fallback upper-slice row bounds at 0 when fewer than `max_rows` rows exist.
    fn tail_visible_lines(&mut self, max_rows: usize) -> Result<Vec<String>, CoreError> {
        if max_rows == 0 {
            return Ok(Vec::new());
        }

        let snapshot = self
            .render_state
            .update(&self.terminal)
            .map_err(|err| CoreError::backend("ghostty tail render update", err.to_string()))?;
        let rows =
            usize::from(snapshot.rows().map_err(|err| {
                CoreError::backend("ghostty tail snapshot rows", err.to_string())
            })?);
        if rows == 0 {
            return Ok(Vec::new());
        }

        let start_row = rows.saturating_sub(max_rows);
        let tail_lines = extract_row_range_text(
            &mut self.row_iter,
            &mut self.cell_iter,
            &snapshot,
            start_row,
            rows,
        )?;
        let trailing_empty = tail_lines
            .iter()
            .rev()
            .take_while(|line| line.is_empty())
            .count();

        if trailing_empty == 0 || start_row == 0 {
            let end = tail_lines.len() - trailing_empty;
            return Ok(tail_lines[..end].to_vec());
        }

        if trailing_empty < tail_lines.len() {
            let populated_tail = &tail_lines[..tail_lines.len() - trailing_empty];
            let needed_upper = max_rows.saturating_sub(populated_tail.len());
            let upper_start = start_row.saturating_sub(needed_upper);
            let mut combined = extract_row_range_text(
                &mut self.row_iter,
                &mut self.cell_iter,
                &snapshot,
                upper_start,
                start_row,
            )?;
            combined.extend_from_slice(populated_tail);
            return Ok(combined);
        }

        let upper_lines = extract_row_range_text(
            &mut self.row_iter,
            &mut self.cell_iter,
            &snapshot,
            0,
            start_row,
        )?;
        let Some(last_non_empty) = upper_lines.iter().rposition(|line| !line.is_empty()) else {
            return Ok(Vec::new());
        };
        let end = last_non_empty + 1;
        let start = end.saturating_sub(max_rows);
        Ok(upper_lines[start..end].to_vec())
    }

    fn scroll_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        let viewport_scroll = match scroll {
            TerminalScroll::Delta(delta) => ScrollViewport::Delta(delta),
            TerminalScroll::Top => ScrollViewport::Top,
            TerminalScroll::Bottom => ScrollViewport::Bottom,
        };
        self.terminal.scroll_viewport(viewport_scroll);
        Ok(())
    }

    fn drain_events(&mut self) -> Vec<TerminalEvent> {
        self.collect_terminal_events();
        std::mem::take(&mut self.queued_events)
    }

    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
        self.terminal
            .mode(Mode::BRACKETED_PASTE)
            .map_err(|err| CoreError::backend("ghostty bracketed paste mode", err.to_string()))
    }

    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
        self.terminal
            .mode(Mode::DECCKM)
            .map_err(|err| CoreError::backend("ghostty decckm mode", err.to_string()))
    }

    fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
        self.terminal
            .mode(Mode::FOCUS_EVENT)
            .map_err(|err| CoreError::backend("ghostty focus event mode", err.to_string()))
    }
}

/// Converts a core `TerminalRgb` color into `ghostty_vt::RgbColor`.
const fn to_ghostty_rgb(color: TerminalRgb) -> RgbColor {
    RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
    }
}

/// Converts a `ghostty_vt::RgbColor` into a core `TerminalRgb`.
const fn from_ghostty_rgb(color: RgbColor) -> TerminalRgb {
    TerminalRgb {
        r: color.r,
        g: color.g,
        b: color.b,
    }
}

/// Extracts a bounded UTF-8 text payload from a write-only OSC 52 clipboard event.
///
/// Only standard system clipboard writes with `text/plain` (or untyped) content within
/// `MAX_OSC52_CLIPBOARD_BYTES` are accepted; clipboard read queries remain unsupported.
fn extract_osc52_clipboard_text(write: &ClipboardWrite) -> Option<String> {
    if write.location != ClipboardLocation::Standard {
        return None;
    }
    let content = write.contents.iter().find(|entry| {
        entry.mime.is_empty()
            || entry.mime.eq_ignore_ascii_case("text/plain")
            || entry.mime.to_ascii_lowercase().starts_with("text/plain;")
    })?;
    if content.data.is_empty() || content.data.len() > MAX_OSC52_CLIPBOARD_BYTES {
        return None;
    }
    std::str::from_utf8(&content.data).ok().map(str::to_string)
}
