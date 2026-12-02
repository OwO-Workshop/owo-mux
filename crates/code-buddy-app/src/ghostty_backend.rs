use code_buddy_core::{
    CellSemanticContent, CoreError, DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR,
    DEFAULT_TERMINAL_FG, KeyModifiers, MAX_OSC52_CLIPBOARD_BYTES, OscSignalScanner,
    TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle, TerminalCursor,
    TerminalEvent, TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent,
    TerminalMouseSurface, TerminalPalette, TerminalRgb, TerminalRow, TerminalScroll, TerminalSize,
    TerminalSnapshot,
};
use ghostty_vt::error::Error as GhosttyError;
use ghostty_vt::fmt::Format;
use ghostty_vt::key::Mods as GhosttyMods;
use ghostty_vt::mouse::{
    Action as GhosttyMouseAction, Button as GhosttyMouseButton, Encoder as GhosttyMouseEncoder,
    EncoderSize as GhosttyMouseEncoderSize, Event as GhosttyMouseEvent,
    Position as GhosttyMousePosition,
};
use ghostty_vt::render::{CellIterator, RenderState, RowIterator, Snapshot};
use ghostty_vt::screen::{
    CellSemanticContent as GhosttyCellSemanticContent, CellWide, GridRef, Screen as GhosttyScreen,
};
use ghostty_vt::selection::FormatOptions;
use ghostty_vt::style::{RgbColor, Underline};
use ghostty_vt::terminal::{
    ClipboardLocation, ClipboardWrite, Event as GhosttyEvent, Mode, Options, Point,
    PointCoordinate, ScrollViewport, Terminal,
};

/// Default scrollback memory cap per Session terminal (~10 MB, matching Ghostty defaults).
const DEFAULT_MAX_SCROLLBACK_BYTES: usize = 10 * 1024 * 1024;
/// Initial stack buffer capacity in bytes for `GridRef::hyperlink_uri` avoiding heap allocation on typical URLs.
const HYPERLINK_STACK_BUF_BYTES: usize = 512;
/// Maximum OSC 8 hyperlink URI byte length accepted from untrusted VT streams (8 KiB matches browser URL caps).
const MAX_HYPERLINK_URI_BYTES: usize = 8 * 1024;

/// `TerminalBackend` adapter backed by `libghostty-vt 1.0` (`ghostty-vt`).
pub struct GhosttyTerminalBackend {
    terminal: Terminal,
    render_state: RenderState,
    row_iter: RowIterator,
    cell_iter: CellIterator,
    mouse_encoder: GhosttyMouseEncoder,
    mouse_event: GhosttyMouseEvent,
    last_motion_report: Option<(
        TerminalCellPoint,
        Option<TerminalMouseButton>,
        bool,
        bool,
        bool,
    )>,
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
        let mouse_encoder = GhosttyMouseEncoder::new()
            .map_err(|err| CoreError::backend("ghostty mouse encoder init", err.to_string()))?;
        let mouse_event = GhosttyMouseEvent::new()
            .map_err(|err| CoreError::backend("ghostty mouse event init", err.to_string()))?;

        Ok(Self {
            terminal,
            render_state,
            row_iter,
            cell_iter,
            mouse_encoder,
            mouse_event,
            last_motion_report: None,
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
        self.last_motion_report = None;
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
        self.last_motion_report = None;
        self.mouse_encoder.reset();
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
                let semantic_content = match raw_cell.semantic_content().map_err(|err| {
                    CoreError::backend("ghostty cell semantic_content", err.to_string())
                })? {
                    GhosttyCellSemanticContent::Output => CellSemanticContent::Output,
                    GhosttyCellSemanticContent::Input => CellSemanticContent::Input,
                    GhosttyCellSemanticContent::Prompt => CellSemanticContent::Prompt,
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
                    semantic_content,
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

    fn mouse_tracking_enabled(&self) -> Result<bool, CoreError> {
        self.terminal
            .is_mouse_tracking()
            .map_err(|err| CoreError::backend("ghostty mouse tracking query", err.to_string()))
    }

    fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        self.terminal
            .active_screen()
            .map(|screen| screen == GhosttyScreen::Alternate)
            .map_err(|err| CoreError::backend("ghostty active screen query", err.to_string()))
    }

    fn viewport_is_active(&self) -> Result<bool, CoreError> {
        self.terminal
            .is_viewport_active()
            .map_err(|err| CoreError::backend("ghostty viewport active query", err.to_string()))
    }

    fn cursor_at_prompt(&self) -> Result<bool, CoreError> {
        self.terminal
            .is_cursor_at_prompt()
            .map_err(|err| CoreError::backend("ghostty cursor at prompt query", err.to_string()))
    }

    fn cursor_pending_wrap(&self) -> Result<bool, CoreError> {
        self.terminal
            .is_cursor_pending_wrap()
            .map_err(|err| CoreError::backend("ghostty cursor pending wrap query", err.to_string()))
    }

    fn alt_scroll_enabled(&self) -> Result<bool, CoreError> {
        self.terminal
            .mode(Mode::ALT_SCROLL)
            .map_err(|err| CoreError::backend("ghostty alt scroll mode", err.to_string()))
    }

    fn encode_mouse_event(
        &mut self,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
    ) -> Result<Vec<u8>, CoreError> {
        if !self.mouse_tracking_enabled()? {
            self.last_motion_report = None;
            self.mouse_encoder.reset();
            return Ok(Vec::new());
        }

        let sgr_pixels = self
            .terminal
            .mode(Mode::SGR_PIXELS_MOUSE)
            .map_err(|err| CoreError::backend("ghostty sgr pixels mode", err.to_string()))?;

        let clamped_col = event.cell.col.min(self.size.cols().saturating_sub(1));
        let clamped_row = event.cell.row.min(self.size.rows().saturating_sub(1));
        let motion_key = (
            TerminalCellPoint {
                col: clamped_col,
                row: clamped_row,
            },
            event.button,
            event.modifiers.shift,
            event.modifiers.alt,
            event.modifiers.control,
        );
        if sgr_pixels {
            self.last_motion_report = None;
        } else if event.action == TerminalMouseAction::Motion {
            if self.last_motion_report == Some(motion_key) {
                return Ok(Vec::new());
            }
        } else {
            self.last_motion_report = None;
            self.mouse_encoder.reset();
        }

        let (encoder_size, position) = if sgr_pixels {
            let screen_width = surface.width_px.max(1);
            let screen_height = surface.height_px.max(1);
            let pad_x = surface.padding_px.min(screen_width.saturating_sub(1) / 2);
            let pad_y = surface.padding_px.min(screen_height.saturating_sub(1) / 2);
            (
                GhosttyMouseEncoderSize {
                    screen_width,
                    screen_height,
                    cell_width: surface.cell_width_px.max(1),
                    cell_height: surface.cell_height_px.max(1),
                    padding_top: pad_y,
                    padding_bottom: pad_y,
                    padding_right: pad_x,
                    padding_left: pad_x,
                },
                GhosttyMousePosition {
                    x: sanitize_pixel_coordinate(event.surface_x_px),
                    y: sanitize_pixel_coordinate(event.surface_y_px),
                },
            )
        } else {
            let cell_width = self.size.cell_width_px().max(1);
            let cell_height = self.size.cell_height_px().max(1);
            let screen_width = u32::from(self.size.cols())
                .saturating_mul(cell_width)
                .max(1);
            let screen_height = u32::from(self.size.rows())
                .saturating_mul(cell_height)
                .max(1);
            (
                GhosttyMouseEncoderSize {
                    screen_width,
                    screen_height,
                    cell_width,
                    cell_height,
                    padding_top: 0,
                    padding_bottom: 0,
                    padding_right: 0,
                    padding_left: 0,
                },
                GhosttyMousePosition {
                    x: (f32::from(clamped_col) + 0.5) * (cell_width as f32),
                    y: (f32::from(clamped_row) + 0.5) * (cell_height as f32),
                },
            )
        };

        self.mouse_encoder
            .set_options_from_terminal(&self.terminal)
            .set_size(encoder_size)
            .set_any_button_pressed(event.any_button_pressed)
            .set_track_last_cell(false);

        self.mouse_event
            .set_action(to_ghostty_mouse_action(event.action))
            .set_button(event.button.map(to_ghostty_mouse_button))
            .set_mods(to_ghostty_mods(event.modifiers))
            .set_position(position);

        let mut encoded = Vec::new();
        self.mouse_encoder
            .encode_to_vec(&self.mouse_event, &mut encoded)
            .map_err(|err| CoreError::backend("ghostty encode mouse event", err.to_string()))?;
        if event.action == TerminalMouseAction::Motion && !sgr_pixels && !encoded.is_empty() {
            self.last_motion_report = Some(motion_key);
        }
        Ok(encoded)
    }

    fn hyperlink_at(&self, col: u16, row: u16) -> Result<Option<String>, CoreError> {
        if col >= self.size.cols() || row >= self.size.rows() {
            return Ok(None);
        }
        let Some(mut grid_ref) =
            viewport_grid_ref(&self.terminal, col, row, "ghostty hyperlink grid ref")?
        else {
            return Ok(None);
        };
        let mut cell = grid_ref
            .cell()
            .map_err(|err| CoreError::backend("ghostty hyperlink cell", err.to_string()))?;
        let wide = cell
            .wide()
            .map_err(|err| CoreError::backend("ghostty hyperlink cell wide", err.to_string()))?;
        if wide == CellWide::SpacerTail
            && let Some(lead_col) = col.checked_sub(1)
            && let Some(lead_ref) = viewport_grid_ref(
                &self.terminal,
                lead_col,
                row,
                "ghostty hyperlink lead grid ref",
            )?
        {
            grid_ref = lead_ref;
            cell = grid_ref.cell().map_err(|err| {
                CoreError::backend("ghostty hyperlink lead cell", err.to_string())
            })?;
        } else if wide == CellWide::SpacerHead
            && let Some(next_row) = row.checked_add(1)
            && next_row < self.size.rows()
            && let Some(next_ref) = viewport_grid_ref(
                &self.terminal,
                0,
                next_row,
                "ghostty hyperlink wrapped lead grid ref",
            )?
        {
            grid_ref = next_ref;
            cell = grid_ref.cell().map_err(|err| {
                CoreError::backend("ghostty hyperlink wrapped lead cell", err.to_string())
            })?;
        }
        if !cell
            .has_hyperlink()
            .map_err(|err| CoreError::backend("ghostty cell has_hyperlink", err.to_string()))?
        {
            return Ok(None);
        }
        read_grid_ref_hyperlink_uri(&grid_ref)
    }

    fn output_block_at(&self, row: Option<u16>) -> Result<Option<String>, CoreError> {
        let total_rows = self.size.rows();
        let start_row = match row {
            Some(target_row) if target_row < total_rows => target_row,
            Some(_) => return Ok(None),
            None => match total_rows.checked_sub(1) {
                Some(last_row) => last_row,
                None => return Ok(None),
            },
        };

        for candidate_row in (0..=start_row).rev() {
            if let Some(output) = extract_output_at_viewport_row(&self.terminal, candidate_row)? {
                return Ok(Some(output));
            }
        }
        if let Some(after_start) = start_row.checked_add(1) {
            for candidate_row in (after_start..total_rows).rev() {
                if let Some(output) = extract_output_at_viewport_row(&self.terminal, candidate_row)?
                {
                    return Ok(Some(output));
                }
            }
        }
        Ok(None)
    }
}

/// Maps a core `TerminalMouseAction` to `ghostty_vt::mouse::Action`.
const fn to_ghostty_mouse_action(action: TerminalMouseAction) -> GhosttyMouseAction {
    match action {
        TerminalMouseAction::Press => GhosttyMouseAction::Press,
        TerminalMouseAction::Release => GhosttyMouseAction::Release,
        TerminalMouseAction::Motion => GhosttyMouseAction::Motion,
    }
}

/// Maps a core `TerminalMouseButton` to `ghostty_vt::mouse::Button`.
const fn to_ghostty_mouse_button(button: TerminalMouseButton) -> GhosttyMouseButton {
    match button {
        TerminalMouseButton::Left => GhosttyMouseButton::Left,
        TerminalMouseButton::Middle => GhosttyMouseButton::Middle,
        TerminalMouseButton::Right => GhosttyMouseButton::Right,
        TerminalMouseButton::ScrollUp => GhosttyMouseButton::Four,
        TerminalMouseButton::ScrollDown => GhosttyMouseButton::Five,
    }
}

/// Maps core `KeyModifiers` into `ghostty_vt::key::Mods`.
fn to_ghostty_mods(modifiers: KeyModifiers) -> GhosttyMods {
    let mut mods = GhosttyMods::empty();
    if modifiers.shift {
        mods |= GhosttyMods::SHIFT;
    }
    if modifiers.alt {
        mods |= GhosttyMods::ALT;
    }
    if modifiers.control {
        mods |= GhosttyMods::CTRL;
    }
    if modifiers.platform {
        mods |= GhosttyMods::SUPER;
    }
    mods
}

/// Maximum UTF-8 byte length extracted for one OSC 133 command output block (1 MiB bounds clipboard memory against huge scrollback dumps).
const MAX_OUTPUT_BLOCK_BYTES: usize = 1024 * 1024;
/// Initial buffer size in bytes for `Terminal::format_selection_buf` before retrying up to `MAX_OUTPUT_BLOCK_BYTES` (4 KiB covers typical command output in one pass).
const OUTPUT_BLOCK_INITIAL_BUF_BYTES: usize = 4 * 1024;

/// Clamps non-finite or negative pixel coordinates to `0.0` before passing them to `libghostty-vt`.
fn sanitize_pixel_coordinate(coord: f32) -> f32 {
    if coord.is_finite() && coord > 0.0 {
        coord
    } else {
        0.0
    }
}

/// Resolves a viewport `(col, row)` coordinate into a short-lived `libghostty-vt` `GridRef`, mapping `InvalidValue` to `Ok(None)`.
fn viewport_grid_ref<'a>(
    terminal: &'a Terminal,
    col: u16,
    row: u16,
    context: &'static str,
) -> Result<Option<GridRef<'a>>, CoreError> {
    match terminal.grid_ref(Point::Viewport(PointCoordinate {
        x: col,
        y: u32::from(row),
    })) {
        Ok(grid_ref) => Ok(Some(grid_ref)),
        Err(GhosttyError::InvalidValue) => Ok(None),
        Err(err) => Err(CoreError::backend(context, err.to_string())),
    }
}

/// Reads a bounded UTF-8 OSC 8 hyperlink URI from `grid_ref`, using a stack buffer first and retrying
/// once on `OutOfSpace` up to `MAX_HYPERLINK_URI_BYTES`.
fn read_grid_ref_hyperlink_uri(grid_ref: &GridRef<'_>) -> Result<Option<String>, CoreError> {
    let mut stack_buf = [0u8; HYPERLINK_STACK_BUF_BYTES];
    match grid_ref.hyperlink_uri(&mut stack_buf) {
        Ok(0) => Ok(None),
        Ok(len) => Ok(stack_buf.get(..len).and_then(decode_non_empty_utf8_uri)),
        Err(GhosttyError::OutOfSpace { required }) => {
            if required == 0 || required > MAX_HYPERLINK_URI_BYTES {
                return Ok(None);
            }
            let mut heap_buf = vec![0u8; required];
            match grid_ref.hyperlink_uri(&mut heap_buf) {
                Ok(0) => Ok(None),
                Ok(len) => Ok(heap_buf.get(..len).and_then(decode_non_empty_utf8_uri)),
                Err(err) => Err(CoreError::backend(
                    "ghostty hyperlink uri retry",
                    err.to_string(),
                )),
            }
        }
        Err(err) => Err(CoreError::backend("ghostty hyperlink uri", err.to_string())),
    }
}

/// Decodes raw OSC 8 URI bytes as non-empty UTF-8 without failing the UI on malformed byte sequences.
fn decode_non_empty_utf8_uri(bytes: &[u8]) -> Option<String> {
    let uri = std::str::from_utf8(bytes).ok()?;
    if uri.is_empty() {
        None
    } else {
        Some(uri.to_string())
    }
}

/// Derives and formats the bounded OSC 133 command output selection covering viewport `row`, if any.
fn extract_output_at_viewport_row(
    terminal: &Terminal,
    row: u16,
) -> Result<Option<String>, CoreError> {
    let Some(grid_ref) = viewport_grid_ref(terminal, 0, row, "ghostty output grid ref")? else {
        return Ok(None);
    };
    let Some(selection) = terminal
        .select_output(grid_ref)
        .map_err(|err| CoreError::backend("ghostty select output", err.to_string()))?
    else {
        return Ok(None);
    };
    let mut buf = vec![0u8; OUTPUT_BLOCK_INITIAL_BUF_BYTES];
    let make_options = || {
        FormatOptions::new()
            .with_emit_format(Format::Plain)
            .with_unwrap(true)
            .with_trim(true)
            .with_selection(&selection)
    };
    let len = match terminal.format_selection_buf(make_options(), &mut buf) {
        Ok(Some(len)) => len,
        Ok(None) => return Ok(None),
        Err(GhosttyError::OutOfSpace { required }) => {
            if required == 0 || required > MAX_OUTPUT_BLOCK_BYTES {
                return Ok(None);
            }
            buf.resize(required, 0);
            match terminal.format_selection_buf(make_options(), &mut buf) {
                Ok(Some(len)) => len,
                Ok(None) => return Ok(None),
                Err(err) => {
                    return Err(CoreError::backend(
                        "ghostty format output retry",
                        err.to_string(),
                    ));
                }
            }
        }
        Err(err) => {
            return Err(CoreError::backend("ghostty format output", err.to_string()));
        }
    };
    let Some(slice) = buf.get(..len) else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(slice)
        .trim_end_matches(['\n', '\r'])
        .to_string();
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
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
