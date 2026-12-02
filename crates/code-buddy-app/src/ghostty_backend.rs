use std::sync::Arc;

use code_buddy_core::{
    ABSENT_ROW_ID, CellGlyph, CellSemanticContent, CoreError, DEFAULT_TERMINAL_BG,
    DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, KeyModifiers, MAX_OSC52_CLIPBOARD_BYTES,
    OscSignalScanner, TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle,
    TerminalCursor, TerminalEvent, TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent,
    TerminalMouseSurface, TerminalPalette, TerminalRgb, TerminalRowMeta, TerminalScroll,
    TerminalSize, TerminalSnapshot,
};
use ghostty_vt::error::Error as GhosttyError;
use ghostty_vt::fmt::Format;
use ghostty_vt::key::Mods as GhosttyMods;
use ghostty_vt::mouse::{
    Action as GhosttyMouseAction, Button as GhosttyMouseButton, Encoder as GhosttyMouseEncoder,
    EncoderSize as GhosttyMouseEncoderSize, Event as GhosttyMouseEvent,
    Position as GhosttyMousePosition,
};
use ghostty_vt::render::{CellIterator, Dirty, RenderState, RowIteration, RowIterator, Snapshot};
use ghostty_vt::screen::{
    CellContentTag, CellSemanticContent as GhosttyCellSemanticContent, CellWide, GridRef,
    Screen as GhosttyScreen,
};
use ghostty_vt::selection::FormatOptions;
use ghostty_vt::style::{
    Id as GhosttyStyleId, RgbColor, Style as GhosttyStyle, StyleColor, Underline,
};
use ghostty_vt::terminal::{
    ClipboardLocation, ClipboardWrite, Event as GhosttyEvent, Mode, Options, Point,
    PointCoordinate, ScrollViewport, Terminal,
};

/// Default scrollback memory cap per Session terminal (~10 MB, matching Ghostty defaults).
const DEFAULT_MAX_SCROLLBACK_BYTES: usize = 10 * 1024 * 1024;
/// FxHash-style 64-bit word multiplier for fast per-row content fingerprinting.
const ROW_HASH_MULTIPLIER: u64 = 0x517c_c1b7_2722_0a95;
/// Bit rotation applied per word when mixing cell fields into the row content fingerprint.
const ROW_HASH_ROTATE_BITS: u32 = 5;
/// Initial stack buffer capacity in bytes for `GridRef::hyperlink_uri` avoiding heap allocation on typical URLs.
const HYPERLINK_STACK_BUF_BYTES: usize = 512;
/// Maximum OSC 8 hyperlink URI byte length accepted from untrusted VT streams (8 KiB matches browser URL caps).
const MAX_HYPERLINK_URI_BYTES: usize = 8 * 1024;

/// Compact per-row identity, content hash, and generation retained across updates so scrolled rows keep their `ShapedLine` cache entries.
#[derive(Clone, Copy, Default)]
struct RowFingerprint {
    row_id: [u64; 2],
    content_hash: u64,
    generation: u64,
}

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
    backing_snapshot: Option<Arc<TerminalSnapshot>>,
    row_fingerprints: Vec<RowFingerprint>,
    next_fingerprints_scratch: Vec<RowFingerprint>,
    updated_rows_scratch: Vec<(usize, RowFingerprint)>,
    next_row_generation: u64,
    grapheme_scratch: String,
    graphemes_need_compaction: bool,
    has_semantic_prompts: bool,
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
            backing_snapshot: None,
            row_fingerprints: Vec::new(),
            next_fingerprints_scratch: Vec::new(),
            updated_rows_scratch: Vec::new(),
            next_row_generation: 1,
            grapheme_scratch: String::new(),
            graphemes_need_compaction: false,
            has_semantic_prompts: false,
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
        let prev_len = self.queued_events.len();
        self.signal_scanner.feed(bytes, &mut self.queued_events);
        if !self.has_semantic_prompts
            && self.queued_events[prev_len..]
                .iter()
                .any(|event| matches!(event, TerminalEvent::ShellIntegration(_)))
        {
            self.has_semantic_prompts = true;
        }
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
        self.snapshot_shared().map(|shared| (*shared).clone())
    }

    fn snapshot_shared(&mut self) -> Result<Arc<TerminalSnapshot>, CoreError> {
        let snapshot = self
            .render_state
            .update(&self.terminal)
            .map_err(|err| CoreError::backend("ghostty render update", err.to_string()))?;

        let dirty = snapshot
            .dirty()
            .map_err(|err| CoreError::backend("ghostty snapshot dirty", err.to_string()))?;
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

        let cursor = cursor_from_ghostty(ghostty_cursor);
        let palette = palette_from_ghostty(&colors);
        let cols_usize = usize::from(cols);
        let rows_usize = usize::from(rows);
        let expected_cells = cols_usize.checked_mul(rows_usize).ok_or_else(|| {
            CoreError::backend("ghostty snapshot size", "grid cell count overflow")
        })?;

        let has_matching_backing = self.backing_snapshot.as_ref().is_some_and(|backing| {
            backing.cols == cols
                && backing.rows == rows
                && backing.row_meta.len() == rows_usize
                && backing.cells.len() == expected_cells
        });

        if dirty == Dirty::Clean
            && has_matching_backing
            && !self.graphemes_need_compaction
            && let Some(backing) = self.backing_snapshot.as_mut()
        {
            if backing.cursor != cursor || backing.palette != palette {
                let mutable = Arc::make_mut(backing);
                mutable.cursor = cursor;
                mutable.palette = palette;
            }
            return Ok(Arc::clone(backing));
        }

        let is_partial = dirty == Dirty::Partial && has_matching_backing;
        if !has_matching_backing {
            self.backing_snapshot = Some(Arc::new(TerminalSnapshot::blank(cols, rows)));
            self.row_fingerprints.clear();
            self.row_fingerprints
                .resize(rows_usize, RowFingerprint::default());
            self.graphemes_need_compaction = false;
        } else if self.row_fingerprints.len() != rows_usize {
            self.row_fingerprints
                .resize(rows_usize, RowFingerprint::default());
        }

        let Some(backing) = self.backing_snapshot.as_mut() else {
            return Err(CoreError::backend(
                "ghostty snapshot backing",
                "missing initialized snapshot backing",
            ));
        };
        let target = Arc::make_mut(backing);
        target.cursor = cursor;
        target.palette = palette;

        let extraction_result: Result<(), CoreError> = (|| {
            let mut row_iteration = self
                .row_iter
                .update(&snapshot)
                .map_err(|err| CoreError::backend("ghostty row iter", err.to_string()))?;

            if is_partial {
                self.updated_rows_scratch.clear();
                while let Some((viewport_y, row)) = row_iteration.next_dirty() {
                    let row_idx = usize::from(viewport_y);
                    if row_idx >= rows_usize {
                        continue;
                    }
                    if target
                        .row_meta
                        .get(row_idx)
                        .is_some_and(|meta| meta.has_graphemes)
                    {
                        self.graphemes_need_compaction = true;
                    }
                    let fingerprint = extract_row_into_snapshot(
                        &mut self.cell_iter,
                        row,
                        row_idx,
                        cols_usize,
                        &colors.palette,
                        self.has_semantic_prompts,
                        &mut self.grapheme_scratch,
                        &self.row_fingerprints,
                        &mut self.next_row_generation,
                        target,
                    )?;
                    self.updated_rows_scratch.push((row_idx, fingerprint));
                }
                for &(row_idx, fingerprint) in &self.updated_rows_scratch {
                    if let Some(slot) = self.row_fingerprints.get_mut(row_idx) {
                        *slot = fingerprint;
                    }
                }
                if self.graphemes_need_compaction {
                    target.compact_graphemes();
                    self.graphemes_need_compaction = false;
                }
            } else {
                target.graphemes.clear();
                self.graphemes_need_compaction = false;
                self.next_fingerprints_scratch.clear();
                self.next_fingerprints_scratch
                    .resize(rows_usize, RowFingerprint::default());
                let mut row_idx = 0usize;
                while let Some(row) = row_iteration.next() {
                    if row_idx >= rows_usize {
                        break;
                    }
                    let fingerprint = extract_row_into_snapshot(
                        &mut self.cell_iter,
                        row,
                        row_idx,
                        cols_usize,
                        &colors.palette,
                        self.has_semantic_prompts,
                        &mut self.grapheme_scratch,
                        &self.row_fingerprints,
                        &mut self.next_row_generation,
                        target,
                    )?;
                    if let Some(slot) = self.next_fingerprints_scratch.get_mut(row_idx) {
                        *slot = fingerprint;
                    }
                    row_idx += 1;
                }
                while row_idx < rows_usize {
                    if let Some(row_cells) = target.row_cells_mut(row_idx) {
                        row_cells.fill(TerminalCell::blank());
                    }
                    if let Some(meta) = target.row_meta.get_mut(row_idx) {
                        *meta = TerminalRowMeta::default();
                    }
                    row_idx += 1;
                }
                std::mem::swap(
                    &mut self.row_fingerprints,
                    &mut self.next_fingerprints_scratch,
                );
            }

            snapshot
                .clean()
                .map_err(|err| CoreError::backend("ghostty snapshot clean", err.to_string()))
        })();

        if let Err(err) = extraction_result {
            self.backing_snapshot = None;
            self.row_fingerprints.clear();
            self.graphemes_need_compaction = false;
            return Err(err);
        }

        let Some(updated) = self.backing_snapshot.as_ref() else {
            return Err(CoreError::backend(
                "ghostty snapshot backing",
                "missing updated snapshot backing",
            ));
        };
        Ok(Arc::clone(updated))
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

/// Extracts one dirty `libghostty-vt` row into `target` using `is_styled`, `has_grapheme_cluster`, `codepoint`, and per-row `style_id` fast paths.
#[allow(clippy::too_many_arguments)]
fn extract_row_into_snapshot(
    cell_iter: &mut CellIterator,
    row: &RowIteration<'_>,
    row_idx: usize,
    cols_usize: usize,
    palette_256: &[RgbColor; 256],
    has_semantic_prompts: bool,
    grapheme_scratch: &mut String,
    prev_fingerprints: &[RowFingerprint],
    next_row_generation: &mut u64,
    target: &mut TerminalSnapshot,
) -> Result<RowFingerprint, CoreError> {
    let raw_row = row
        .raw_row()
        .map_err(|err| CoreError::backend("ghostty raw row", err.to_string()))?;
    let row_id = row
        .id()
        .map_err(|err| CoreError::backend("ghostty row id", err.to_string()))?
        .0;
    let wrapped = raw_row
        .is_wrapped()
        .map_err(|err| CoreError::backend("ghostty row wrapped", err.to_string()))?;
    let row_styled = raw_row
        .is_styled()
        .map_err(|err| CoreError::backend("ghostty row is_styled", err.to_string()))?;
    let row_has_grapheme = raw_row
        .has_grapheme_cluster()
        .map_err(|err| CoreError::backend("ghostty row has_grapheme", err.to_string()))?;

    let mut cell_iteration = cell_iter
        .update(row)
        .map_err(|err| CoreError::backend("ghostty cell iter", err.to_string()))?;

    let row_start = row_idx
        .checked_mul(cols_usize)
        .ok_or_else(|| CoreError::backend("ghostty row offset", "row cell offset overflow"))?;
    let mut cached_style: Option<(GhosttyStyleId, TerminalCellStyle)> = None;
    let mut has_bg_or_inverse = false;
    let mut has_graphemes = false;
    let mut content_hash = fold_u64(ROW_HASH_MULTIPLIER, u64::from(wrapped));
    let mut col_idx = 0usize;

    while let Some(cell) = cell_iteration.next() {
        if col_idx >= cols_usize {
            break;
        }
        let raw_cell = cell
            .raw_cell()
            .map_err(|err| CoreError::backend("ghostty raw cell", err.to_string()))?;
        let wide = raw_cell
            .wide()
            .map_err(|err| CoreError::backend("ghostty cell wide", err.to_string()))?;
        let display_width = cell_display_width(wide);
        let semantic_content = if has_semantic_prompts {
            semantic_content_from_ghostty(raw_cell.semantic_content().map_err(|err| {
                CoreError::backend("ghostty cell semantic_content", err.to_string())
            })?)
        } else {
            CellSemanticContent::Output
        };

        let (glyph, bg_only_color) = if !row_has_grapheme {
            let codepoint = raw_cell
                .codepoint()
                .map_err(|err| CoreError::backend("ghostty cell codepoint", err.to_string()))?;
            if codepoint != 0 {
                let glyph_val = if display_width == 0 {
                    CellGlyph::EMPTY
                } else {
                    char::from_u32(codepoint).map_or(CellGlyph::EMPTY, CellGlyph::from_char)
                };
                (glyph_val, None)
            } else {
                let bg_only = match raw_cell.content_tag().map_err(|err| {
                    CoreError::backend("ghostty cell content_tag", err.to_string())
                })? {
                    CellContentTag::BgColorRgb => {
                        let rgb = raw_cell.bg_color_rgb().map_err(|err| {
                            CoreError::backend("ghostty cell bg_rgb", err.to_string())
                        })?;
                        Some(from_ghostty_rgb(rgb))
                    }
                    CellContentTag::BgColorPalette => {
                        let idx = raw_cell.bg_color_palette().map_err(|err| {
                            CoreError::backend("ghostty cell bg_palette", err.to_string())
                        })?;
                        Some(from_ghostty_rgb(palette_256[usize::from(idx.0)]))
                    }
                    CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => None,
                };
                (CellGlyph::EMPTY, bg_only)
            }
        } else {
            match raw_cell
                .content_tag()
                .map_err(|err| CoreError::backend("ghostty cell content_tag", err.to_string()))?
            {
                CellContentTag::Codepoint => {
                    let codepoint = raw_cell.codepoint().map_err(|err| {
                        CoreError::backend("ghostty cell codepoint", err.to_string())
                    })?;
                    let glyph_val = if display_width == 0 || codepoint == 0 {
                        CellGlyph::EMPTY
                    } else {
                        char::from_u32(codepoint).map_or(CellGlyph::EMPTY, CellGlyph::from_char)
                    };
                    (glyph_val, None)
                }
                CellContentTag::CodepointGrapheme => {
                    let glyph_val = if display_width == 0 {
                        CellGlyph::EMPTY
                    } else {
                        grapheme_scratch.clear();
                        cell.graphemes_utf8(grapheme_scratch).map_err(|err| {
                            CoreError::backend("ghostty cell graphemes", err.to_string())
                        })?;
                        target.intern_grapheme(grapheme_scratch)
                    };
                    (glyph_val, None)
                }
                CellContentTag::BgColorRgb => {
                    let rgb = raw_cell.bg_color_rgb().map_err(|err| {
                        CoreError::backend("ghostty cell bg_rgb", err.to_string())
                    })?;
                    (CellGlyph::EMPTY, Some(from_ghostty_rgb(rgb)))
                }
                CellContentTag::BgColorPalette => {
                    let idx = raw_cell.bg_color_palette().map_err(|err| {
                        CoreError::backend("ghostty cell bg_palette", err.to_string())
                    })?;
                    (
                        CellGlyph::EMPTY,
                        Some(from_ghostty_rgb(palette_256[usize::from(idx.0)])),
                    )
                }
            }
        };

        let style = if !row_styled {
            TerminalCellStyle {
                bg: bg_only_color,
                ..TerminalCellStyle::default()
            }
        } else {
            let style_id = raw_cell
                .style_id()
                .map_err(|err| CoreError::backend("ghostty cell style_id", err.to_string()))?;
            let mut resolved = match cached_style {
                Some((prev_id, prev_style)) if prev_id == style_id => prev_style,
                _ => {
                    let has_styling = raw_cell.has_styling().map_err(|err| {
                        CoreError::backend("ghostty cell has_styling", err.to_string())
                    })?;
                    let resolved_style = if has_styling {
                        let raw_style = cell.style().map_err(|err| {
                            CoreError::backend("ghostty cell style", err.to_string())
                        })?;
                        resolve_ghostty_style(&raw_style, palette_256)
                    } else {
                        TerminalCellStyle::default()
                    };
                    cached_style = Some((style_id, resolved_style));
                    resolved_style
                }
            };
            if let Some(bg) = bg_only_color {
                resolved.bg = Some(bg);
            }
            resolved
        };

        has_bg_or_inverse |= style.has_bg_or_inverse();
        has_graphemes |= glyph.is_grapheme_cluster();
        let term_cell = TerminalCell {
            glyph,
            style,
            display_width,
            semantic_content,
        };
        content_hash = fold_cell_hash(content_hash, &term_cell, target);
        if let Some(slot) = target.cells.get_mut(row_start + col_idx) {
            *slot = term_cell;
        }
        col_idx += 1;
    }

    while col_idx < cols_usize {
        let blank = TerminalCell::blank();
        content_hash = fold_cell_hash(content_hash, &blank, target);
        if let Some(slot) = target.cells.get_mut(row_start + col_idx) {
            *slot = blank;
        }
        col_idx += 1;
    }

    let preserved_generation = if row_id != ABSENT_ROW_ID {
        prev_fingerprints
            .get(row_idx)
            .filter(|entry| entry.row_id == row_id && entry.content_hash == content_hash)
            .or_else(|| {
                prev_fingerprints
                    .iter()
                    .find(|entry| entry.row_id == row_id && entry.content_hash == content_hash)
            })
            .map(|entry| entry.generation)
    } else {
        None
    };

    let row_generation = match preserved_generation {
        Some(existing) => existing,
        None => {
            let next = *next_row_generation;
            *next_row_generation = next_row_generation.wrapping_add(1).max(1);
            next
        }
    };

    if let Some(meta) = target.row_meta.get_mut(row_idx) {
        *meta = TerminalRowMeta {
            row_id,
            row_generation,
            wrapped,
            has_bg_or_inverse,
            has_graphemes,
        };
    }

    Ok(RowFingerprint {
        row_id,
        content_hash,
        generation: row_generation,
    })
}

/// Converts a `ghostty_vt::render::Cursor` into a core `TerminalCursor`.
const fn cursor_from_ghostty(cursor: ghostty_vt::render::Cursor) -> TerminalCursor {
    match cursor.viewport {
        Some(viewport) => TerminalCursor {
            col: viewport.x,
            row: viewport.y,
            visible: cursor.visible,
        },
        None => TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
    }
}

/// Converts `ghostty_vt::render::Colors` into a core `TerminalPalette`.
fn palette_from_ghostty(colors: &ghostty_vt::render::Colors) -> TerminalPalette {
    TerminalPalette {
        default_fg: from_ghostty_rgb(colors.foreground),
        default_bg: from_ghostty_rgb(colors.background),
        cursor: colors.cursor.map(from_ghostty_rgb),
    }
}

/// Maps `ghostty_vt::screen::CellWide` to display column width (`1`, `2`, or `0` for spacers).
const fn cell_display_width(wide: CellWide) -> u8 {
    match wide {
        CellWide::Narrow => 1,
        CellWide::Wide => 2,
        CellWide::SpacerTail | CellWide::SpacerHead => 0,
    }
}

/// Maps `ghostty_vt::screen::CellSemanticContent` into core `CellSemanticContent` (`RULE-027`).
const fn semantic_content_from_ghostty(
    semantic: GhosttyCellSemanticContent,
) -> CellSemanticContent {
    match semantic {
        GhosttyCellSemanticContent::Output => CellSemanticContent::Output,
        GhosttyCellSemanticContent::Input => CellSemanticContent::Input,
        GhosttyCellSemanticContent::Prompt => CellSemanticContent::Prompt,
    }
}

/// Resolves a `ghostty_vt::style::Style` against the active 256-color palette without per-cell color FFI calls.
fn resolve_ghostty_style(style: &GhosttyStyle, palette: &[RgbColor; 256]) -> TerminalCellStyle {
    TerminalCellStyle {
        fg: resolve_style_color(style.fg_color, palette),
        bg: resolve_style_color(style.bg_color, palette),
        bold: style.bold,
        italic: style.italic,
        underline: style.underline != Underline::None,
        inverse: style.inverse,
        invisible: style.invisible,
    }
}

/// Resolves a `StyleColor` enum into an optional 24-bit `TerminalRgb`.
const fn resolve_style_color(color: StyleColor, palette: &[RgbColor; 256]) -> Option<TerminalRgb> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(idx) => Some(from_ghostty_rgb(palette[idx.0 as usize])),
        StyleColor::Rgb(rgb) => Some(from_ghostty_rgb(rgb)),
    }
}

/// Folds one cell's visible glyph, style, and width into a fast 64-bit word-level row fingerprint.
#[inline]
fn fold_cell_hash(mut hash: u64, cell: &TerminalCell, snapshot: &TerminalSnapshot) -> u64 {
    let flags = u64::from(cell.display_width)
        | (u64::from(cell.style.bold) << 8)
        | (u64::from(cell.style.italic) << 9)
        | (u64::from(cell.style.underline) << 10)
        | (u64::from(cell.style.inverse) << 11)
        | (u64::from(cell.style.invisible) << 12)
        | (u64::from(cell.style.fg.is_some()) << 13)
        | (u64::from(cell.style.bg.is_some()) << 14)
        | (u64::from(cell.glyph.is_grapheme_cluster()) << 15)
        | (u64::from(cell.style.fg.map_or(0, TerminalRgb::to_u32)) << 16)
        | (u64::from(cell.style.bg.map_or(0, TerminalRgb::to_u32)) << 40);
    hash = fold_u64(hash, flags);
    if let Some(ch) = cell.glyph.inline_char() {
        fold_u64(hash, u64::from(ch as u32))
    } else if let Some(cluster) = snapshot.cell_grapheme(cell) {
        hash = fold_u64(hash, cluster.len() as u64);
        for &byte in cluster.as_bytes() {
            hash = fold_u64(hash, u64::from(byte));
        }
        hash
    } else {
        fold_u64(hash, 0)
    }
}

/// Mixes a 64-bit word into the row content fingerprint in two instructions.
#[inline]
const fn fold_u64(hash: u64, value: u64) -> u64 {
    (hash.rotate_left(ROW_HASH_ROTATE_BITS) ^ value).wrapping_mul(ROW_HASH_MULTIPLIER)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Captures a fresh full-screen reference snapshot from `terminal` without relying on incremental caches.
    fn full_reference_snapshot(terminal: &Terminal) -> Result<TerminalSnapshot, CoreError> {
        let mut ref_state = RenderState::new()
            .map_err(|err| CoreError::backend("ghostty ref render state", err.to_string()))?;
        let mut ref_rows = RowIterator::new()
            .map_err(|err| CoreError::backend("ghostty ref row iter", err.to_string()))?;
        let mut ref_cells = CellIterator::new()
            .map_err(|err| CoreError::backend("ghostty ref cell iter", err.to_string()))?;
        let snapshot = ref_state
            .update(terminal)
            .map_err(|err| CoreError::backend("ghostty ref update", err.to_string()))?;
        let cols = snapshot
            .cols()
            .map_err(|err| CoreError::backend("ghostty ref cols", err.to_string()))?;
        let rows = snapshot
            .rows()
            .map_err(|err| CoreError::backend("ghostty ref rows", err.to_string()))?;
        let colors = snapshot
            .colors()
            .map_err(|err| CoreError::backend("ghostty ref colors", err.to_string()))?;
        let ghostty_cursor = snapshot
            .cursor()
            .map_err(|err| CoreError::backend("ghostty ref cursor", err.to_string()))?;

        let mut out = TerminalSnapshot::blank(cols, rows);
        out.cursor = cursor_from_ghostty(ghostty_cursor);
        out.palette = palette_from_ghostty(&colors);

        let mut row_iteration = ref_rows
            .update(&snapshot)
            .map_err(|err| CoreError::backend("ghostty ref row iter update", err.to_string()))?;
        let mut grapheme_buf = String::new();
        let mut row_idx = 0usize;
        while let Some(row) = row_iteration.next() {
            if row_idx >= usize::from(rows) {
                break;
            }
            let raw_row = row
                .raw_row()
                .map_err(|err| CoreError::backend("ghostty ref raw row", err.to_string()))?;
            let wrapped = raw_row
                .is_wrapped()
                .map_err(|err| CoreError::backend("ghostty ref wrapped", err.to_string()))?;
            let row_id = row
                .id()
                .map_err(|err| CoreError::backend("ghostty ref row id", err.to_string()))?
                .0;
            let mut cell_iteration = ref_cells
                .update(row)
                .map_err(|err| CoreError::backend("ghostty ref cell iter", err.to_string()))?;
            let mut col_idx = 0usize;
            let mut has_bg_or_inverse = false;
            let mut has_graphemes = false;
            let row_start = row_idx * usize::from(cols);

            while let Some(cell) = cell_iteration.next() {
                if col_idx >= usize::from(cols) {
                    break;
                }
                let raw_cell = cell
                    .raw_cell()
                    .map_err(|err| CoreError::backend("ghostty ref raw cell", err.to_string()))?;
                let wide = raw_cell
                    .wide()
                    .map_err(|err| CoreError::backend("ghostty ref wide", err.to_string()))?;
                let display_width = cell_display_width(wide);
                let semantic_content =
                    semantic_content_from_ghostty(raw_cell.semantic_content().map_err(|err| {
                        CoreError::backend("ghostty ref semantic_content", err.to_string())
                    })?);
                let glyph = if display_width == 0 {
                    CellGlyph::EMPTY
                } else {
                    grapheme_buf.clear();
                    cell.graphemes_utf8(&mut grapheme_buf).map_err(|err| {
                        CoreError::backend("ghostty ref graphemes", err.to_string())
                    })?;
                    out.intern_grapheme(&grapheme_buf)
                };
                let fg = cell
                    .fg_color()
                    .map_err(|err| CoreError::backend("ghostty ref fg", err.to_string()))?
                    .map(from_ghostty_rgb);
                let bg = cell
                    .bg_color()
                    .map_err(|err| CoreError::backend("ghostty ref bg", err.to_string()))?
                    .map(from_ghostty_rgb);
                let has_styling = cell.has_styling().map_err(|err| {
                    CoreError::backend("ghostty ref has_styling", err.to_string())
                })?;
                let style = if has_styling {
                    let raw_style = cell
                        .style()
                        .map_err(|err| CoreError::backend("ghostty ref style", err.to_string()))?;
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
                has_bg_or_inverse |= style.has_bg_or_inverse();
                has_graphemes |= glyph.is_grapheme_cluster();
                if let Some(slot) = out.cells.get_mut(row_start + col_idx) {
                    *slot = TerminalCell {
                        glyph,
                        style,
                        display_width,
                        semantic_content,
                    };
                }
                col_idx += 1;
            }
            if let Some(meta) = out.row_meta.get_mut(row_idx) {
                *meta = TerminalRowMeta {
                    row_id,
                    row_generation: 1,
                    wrapped,
                    has_bg_or_inverse,
                    has_graphemes,
                };
            }
            row_idx += 1;
        }
        Ok(out)
    }

    /// Captures an incremental snapshot first (preserving dirty-row semantics), then verifies cell-for-cell parity against a fresh full reference snapshot.
    fn snapshot_and_assert_parity(
        backend: &mut GhosttyTerminalBackend,
        label: &str,
    ) -> Result<Arc<TerminalSnapshot>, CoreError> {
        let actual = backend.snapshot_shared()?;
        let expected = full_reference_snapshot(&backend.terminal)?;
        assert_eq!(actual.cols, expected.cols, "{label}: cols mismatch");
        assert_eq!(actual.rows, expected.rows, "{label}: rows mismatch");
        assert_eq!(actual.cursor, expected.cursor, "{label}: cursor mismatch");
        assert_eq!(
            actual.palette, expected.palette,
            "{label}: palette mismatch"
        );
        assert_eq!(
            actual.row_count(),
            expected.row_count(),
            "{label}: row count mismatch"
        );

        let mut actual_buf = [0u8; 4];
        let mut expected_buf = [0u8; 4];
        for row_idx in 0..expected.row_count() {
            let actual_meta = actual.row_meta(row_idx);
            let expected_meta = expected.row_meta(row_idx);
            assert_eq!(
                actual_meta.map(|meta| (
                    meta.row_id,
                    meta.wrapped,
                    meta.has_bg_or_inverse,
                    meta.has_graphemes
                )),
                expected_meta.map(|meta| (
                    meta.row_id,
                    meta.wrapped,
                    meta.has_bg_or_inverse,
                    meta.has_graphemes
                )),
                "{label}: row {row_idx} metadata mismatch"
            );
            let actual_cells = actual.row_cells(row_idx);
            let expected_cells = expected.row_cells(row_idx);
            assert!(
                actual_cells.is_some() && expected_cells.is_some(),
                "{label}: missing row {row_idx}"
            );
            if let (Some(actual_row), Some(expected_row)) = (actual_cells, expected_cells) {
                for (col_idx, (actual_cell, expected_cell)) in
                    actual_row.iter().zip(expected_row.iter()).enumerate()
                {
                    assert_eq!(
                        actual.cell_text(actual_cell, &mut actual_buf),
                        expected.cell_text(expected_cell, &mut expected_buf),
                        "{label}: text mismatch at ({row_idx}, {col_idx})"
                    );
                    assert_eq!(
                        actual_cell.style, expected_cell.style,
                        "{label}: style mismatch at ({row_idx}, {col_idx})"
                    );
                    assert_eq!(
                        actual_cell.display_width, expected_cell.display_width,
                        "{label}: width mismatch at ({row_idx}, {col_idx})"
                    );
                    assert_eq!(
                        actual_cell.semantic_content, expected_cell.semantic_content,
                        "{label}: semantic_content mismatch at ({row_idx}, {col_idx})"
                    );
                }
            }
        }
        Ok(actual)
    }

    #[test]
    fn ghostty_dirty_row_snapshot_matches_full_reference_across_clean_partial_scroll_resize_alt_and_graphemes()
    -> Result<(), CoreError> {
        let size = TerminalSize::new(32, 6, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;

        backend.feed_bytes(
            concat!(
                "plain row zero\r\n",
                "\x1b[1;3;4;38;2;200;100;50;48;2;10;20;30mstyled\x1b[0m \x1b[7minv\x1b[0m\r\n",
                "\x1b[42m   \x1b[48;2;5;15;25m   \x1b[0m\r\n",
                "wide 漢 and cluster e\u{0301} 👨\u{200D}👩\u{200D}👧\u{200D}👦\r\n",
                "\x1b[38;5;196mpalette-red\x1b[0m\r\n",
                "bottom line"
            )
            .as_bytes(),
        )?;
        let snap1 = snapshot_and_assert_parity(&mut backend, "initial-full")?;
        assert!(!snap1.row_meta[0].has_bg_or_inverse);
        assert!(snap1.row_meta[1].has_bg_or_inverse);
        assert!(snap1.row_meta[2].has_bg_or_inverse);
        assert!(snap1.row_meta[3].has_graphemes);

        let snap1_clean = backend.snapshot_shared()?;
        assert!(Arc::ptr_eq(&snap1, &snap1_clean));
        drop(snap1_clean);
        drop(snap1);

        backend.feed_bytes(b"\x1b[4;1H\x1b[2Kplain ascii replaces cluster")?;
        let snap2 = snapshot_and_assert_parity(&mut backend, "partial-grapheme-overwrite")?;
        assert!(!snap2.row_meta[3].has_graphemes);
        assert!(snap2.graphemes.is_empty());

        drop(snap2);
        backend.feed_bytes(b"\x1b[1;1Hupdated-before-tail")?;
        let tail = backend.tail_visible_lines(6)?;
        assert!(tail.iter().any(|line| line.contains("updated-before-tail")));
        backend.feed_bytes(b"\x1b[6;1H\x1b[2Kupdated-after-tail")?;
        let snap3 = snapshot_and_assert_parity(&mut backend, "after-interleaved-tail")?;

        let prev_row1_id = snap3.row_meta[1].row_id;
        let prev_row1_gen = snap3.row_meta[1].row_generation;
        drop(snap3);
        backend.feed_bytes(b"\x1b[6;1H\r\nscrolled-in-row")?;
        let snap4 = snapshot_and_assert_parity(&mut backend, "scroll-1-line")?;
        assert_ne!(prev_row1_id, ABSENT_ROW_ID);
        assert_eq!(snap4.row_meta[0].row_id, prev_row1_id);
        assert_eq!(snap4.row_meta[0].row_generation, prev_row1_gen);

        drop(snap4);
        backend.feed_bytes(b"\x1b[?1049h\x1b[1;1Halt screen content")?;
        let snap_alt = snapshot_and_assert_parity(&mut backend, "alt-screen-enter")?;
        drop(snap_alt);

        backend.feed_bytes(b"\x1b[?1049l")?;
        let snap_primary = snapshot_and_assert_parity(&mut backend, "alt-screen-exit")?;
        drop(snap_primary);

        backend.resize(TerminalSize::new(20, 4, 8, 16)?)?;
        let _snap_resized = snapshot_and_assert_parity(&mut backend, "after-resize")?;

        backend.feed_bytes(b"\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07echo hi")?;
        let snap_osc133 = snapshot_and_assert_parity(&mut backend, "osc133-semantic-content")?;
        assert_eq!(
            snap_osc133.cell(0, 0).map(|cell| cell.semantic_content),
            Some(CellSemanticContent::Prompt)
        );
        assert_eq!(
            snap_osc133.cell(0, 2).map(|cell| cell.semantic_content),
            Some(CellSemanticContent::Input)
        );

        Ok(())
    }
}
