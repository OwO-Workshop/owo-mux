use std::sync::Arc;
use std::time::{Duration, Instant};

use ghostty_vt::error::Error as GhosttyError;
use ghostty_vt::fmt::Format;
use ghostty_vt::focus::Event as GhosttyFocusEvent;
use ghostty_vt::key::{
    Action as GhosttyKeyAction, Encoder as GhosttyKeyEncoder, Event as GhosttyKeyEvent,
    Key as GhosttyKey, Mods as GhosttyMods, OptionAsAlt as GhosttyOptionAsAlt,
};
use ghostty_vt::mouse::{
    Action as GhosttyMouseAction, Button as GhosttyMouseButton, Encoder as GhosttyMouseEncoder,
    EncoderSize as GhosttyMouseEncoderSize, Event as GhosttyMouseEvent,
    Position as GhosttyMousePosition,
};
use ghostty_vt::paste as ghostty_paste;
use ghostty_vt::render::{
    CellIterator, CursorVisualStyle, Dirty, Overscan, RenderState, RowIteration, RowIterator,
    Snapshot,
};
use ghostty_vt::screen::{
    Cell as GhosttyCell, CellContentTag, CellSemanticContent as GhosttyCellSemanticContent,
    CellWide, GridRef, Screen as GhosttyScreen, TrackedGridRef,
};
use ghostty_vt::selection::{FormatOptions, Selection};
use ghostty_vt::style::{
    Id as GhosttyStyleId, Palette as GhosttyPalette, PaletteIndex, RgbColor, Style as GhosttyStyle,
    StyleColor, Underline,
};
use ghostty_vt::terminal::{
    ClipboardLocation, ClipboardWrite, ClipboardWritePolicy as GhosttyClipboardWritePolicy,
    ColorScheme as GhosttyColorScheme, CursorStyle as GhosttyCursorStyle, Event as GhosttyEvent,
    Mode, Options, Point, PointCoordinate, PointSpace, ScrollViewport, Terminal,
};
use owo_mux_core::{
    ABSENT_ROW_ID, CellGlyph, CellSemanticContent, CoreError, DEFAULT_TERMINAL_BG,
    DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, DebugBenchmarkSuiteReport, KeyModifiers,
    MAX_OSC52_CLIPBOARD_BYTES, OscSignalScanner, TerminalBackend, TerminalCell, TerminalCellPoint,
    TerminalCellStyle, TerminalClipboardWritePolicy, TerminalCursor, TerminalCursorStyle,
    TerminalEvent, TerminalKeyAction, TerminalKeyEvent, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseEvent, TerminalMouseSurface, TerminalPalette, TerminalRgb, TerminalRowMeta,
    TerminalScroll, TerminalScrollback, TerminalScrollbackPoint, TerminalSize, TerminalSnapshot,
    TerminalVtConfig, run_debug_benchmark_suite,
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
/// Precomputed `fold_cell_hash` flag word for `TerminalCell::blank()` (`display_width == 1`, all style bits clear).
const BLANK_CELL_HASH_FLAGS: u64 = 1;
/// Safety timeout for DEC Mode 2026 synchronized output (`RenderHold`) so a stuck app cannot freeze rendering forever.
const RENDER_HOLD_TIMEOUT: Duration = Duration::from_secs(1);

/// Boundary state for scanning PTY byte streams for DEC private mode (`ESC [ ?` / `0x9b ?`) or reset sequences across chunk splits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VtModePrefix {
    #[default]
    Idle,
    Esc,
    Csi,
}

/// Returns `true` if `bytes` (continuing from `prefix`) contains a DEC private mode introducer or terminal reset that may alter mouse/alt-screen modes.
fn scan_may_change_mouse_modes(prefix: &mut VtModePrefix, bytes: &[u8]) -> bool {
    let mut hit = false;
    for &b in bytes {
        match (*prefix, b) {
            (_, 0x1b) => *prefix = VtModePrefix::Esc,
            (_, 0x9b) => *prefix = VtModePrefix::Csi,
            (VtModePrefix::Esc, b'[') => *prefix = VtModePrefix::Csi,
            (VtModePrefix::Esc, b'c') => {
                hit = true;
                *prefix = VtModePrefix::Idle;
            }
            (VtModePrefix::Csi, b'?' | b'!') => {
                hit = true;
                *prefix = VtModePrefix::Idle;
            }
            _ => *prefix = VtModePrefix::Idle,
        }
    }
    hit
}

/// Compact per-row identity, content hash, and generation retained across updates so scrolled rows keep their `ShapedLine` cache entries.
#[derive(Clone, Copy, Default)]
struct RowFingerprint {
    row_id: [u64; 2],
    content_hash: u64,
    generation: u64,
}

/// Ghostty pin on the bottom active row; how far it moves up in screen rows between updates is how many rows were pruned.
struct RowSentinel {
    pin: TrackedGridRef,
    screen_y: u32,
    alternate: bool,
}

/// `TerminalBackend` adapter backed by `libghostty-vt 1.0` (`ghostty-vt`).
pub struct GhosttyTerminalBackend {
    terminal: Terminal,
    render_state: RenderState,
    row_iter: RowIterator,
    cell_iter: CellIterator,
    mouse_encoder: GhosttyMouseEncoder,
    mouse_event: GhosttyMouseEvent,
    key_encoder: GhosttyKeyEncoder,
    key_event: GhosttyKeyEvent,
    last_motion_report: Option<(
        TerminalCellPoint,
        Option<TerminalMouseButton>,
        bool,
        bool,
        bool,
        u16,
    )>,
    size: TerminalSize,
    queued_events: Vec<TerminalEvent>,
    signal_scanner: OscSignalScanner,
    backing_snapshot: Option<Arc<TerminalSnapshot>>,
    overscan_above: Option<Box<TerminalSnapshot>>,
    overscan_below: Option<Box<TerminalSnapshot>>,
    overscan_above_fp: RowFingerprint,
    overscan_below_fp: RowFingerprint,
    row_fingerprints: Vec<RowFingerprint>,
    next_fingerprints_scratch: Vec<RowFingerprint>,
    updated_rows_scratch: Vec<(usize, RowFingerprint)>,
    next_row_generation: u64,
    grapheme_scratch: String,
    graphemes_need_compaction: bool,
    has_semantic_prompts: bool,
    bold_is_bright: bool,
    /// Timestamp when DEC Mode 2026 (`RenderHold(true)`) began; `None` when not held.
    render_hold_since: Option<Instant>,
    /// Cached bitmask of active mouse tracking/encoding modes + alternate screen; invalidated on DEC private mode / reset bytes.
    cached_mouse_mode_bits: Option<u16>,
    /// Boundary parser state for detecting DEC private mode / reset introducers across `feed_bytes` chunks.
    vt_mode_prefix: VtModePrefix,
    /// Counts live FFI refreshes of `mouse_motion_mode_bits` so tests can verify 0-FFI gating on normal PTY output.
    #[cfg(test)]
    mouse_mode_ffi_queries: u64,
    /// Absolute scrollback row of screen row 0: every row pruned (or invalidated) so far.
    scrollback_origin: u64,
    row_sentinel: Option<RowSentinel>,
    /// Screen rows numbered at the last pin; skipping this many invalidates every older row number.
    numbered_rows: u64,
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

        let mut render_state = RenderState::new()
            .map_err(|err| CoreError::backend("ghostty render state init", err.to_string()))?;
        render_state
            .set_overscan(Overscan { above: 1, below: 1 })
            .map_err(|err| CoreError::backend("ghostty render state overscan", err.to_string()))?;
        let row_iter = RowIterator::new()
            .map_err(|err| CoreError::backend("ghostty row iterator init", err.to_string()))?;
        let cell_iter = CellIterator::new()
            .map_err(|err| CoreError::backend("ghostty cell iterator init", err.to_string()))?;
        let mouse_encoder = GhosttyMouseEncoder::new()
            .map_err(|err| CoreError::backend("ghostty mouse encoder init", err.to_string()))?;
        let mouse_event = GhosttyMouseEvent::new()
            .map_err(|err| CoreError::backend("ghostty mouse event init", err.to_string()))?;
        let key_encoder = GhosttyKeyEncoder::new()
            .map_err(|err| CoreError::backend("ghostty key encoder init", err.to_string()))?;
        let key_event = GhosttyKeyEvent::new()
            .map_err(|err| CoreError::backend("ghostty key event init", err.to_string()))?;

        Ok(Self {
            terminal,
            render_state,
            row_iter,
            cell_iter,
            mouse_encoder,
            mouse_event,
            key_encoder,
            key_event,
            last_motion_report: None,
            size,
            queued_events: Vec::new(),
            signal_scanner: OscSignalScanner::new(),
            backing_snapshot: None,
            overscan_above: None,
            overscan_below: None,
            overscan_above_fp: RowFingerprint::default(),
            overscan_below_fp: RowFingerprint::default(),
            row_fingerprints: Vec::new(),
            next_fingerprints_scratch: Vec::new(),
            updated_rows_scratch: Vec::new(),
            next_row_generation: 1,
            grapheme_scratch: String::new(),
            graphemes_need_compaction: false,
            has_semantic_prompts: false,
            bold_is_bright: false,
            render_hold_since: None,
            cached_mouse_mode_bits: None,
            vt_mode_prefix: VtModePrefix::Idle,
            #[cfg(test)]
            mouse_mode_ffi_queries: 0,
            scrollback_origin: 0,
            row_sentinel: None,
            numbered_rows: 0,
        })
        .map(|mut backend| {
            backend.refresh_scrollback_origin(false);
            backend
        })
    }

    /// Advances `scrollback_origin` by the rows Ghostty pruned since the last call, then re-pins the bottom active row.
    ///
    /// A lost pin, a screen switch, or `invalidate` (resize reflow) moves the origin past every row numbered so far,
    /// so selections taken before read as evicted instead of pointing at other text.
    fn track_scrollback_origin(&mut self, invalidate: bool) -> Result<(), CoreError> {
        let alternate = self.active_screen_is_alternate()?;
        let previous = self.row_sentinel.take();
        let pruned = match previous.as_ref() {
            Some(sentinel) if !invalidate && sentinel.alternate == alternate => sentinel
                .pin
                .point(PointSpace::Screen)
                .map_err(|err| CoreError::backend("ghostty sentinel point", err.to_string()))?
                .and_then(|point| sentinel.screen_y.checked_sub(point.y))
                .map(u64::from),
            _ => None,
        };
        let advance = pruned.unwrap_or(self.numbered_rows);
        self.scrollback_origin = self.scrollback_origin.saturating_add(advance);

        let bottom = Point::Active(PointCoordinate {
            x: 0,
            y: u32::from(self.size.rows().saturating_sub(1)),
        });
        let pin = match previous {
            Some(mut sentinel) => {
                sentinel
                    .pin
                    .set(&mut self.terminal, bottom)
                    .map_err(|err| CoreError::backend("ghostty sentinel set", err.to_string()))?;
                sentinel.pin
            }
            None => self
                .terminal
                .track_grid_ref(bottom)
                .map_err(|err| CoreError::backend("ghostty sentinel track", err.to_string()))?,
        };
        let total_rows = self
            .terminal
            .total_rows()
            .map_err(|err| CoreError::backend("ghostty total rows", err.to_string()))?;
        self.numbered_rows = u64::try_from(total_rows).unwrap_or(u64::MAX);
        let Some(screen_y) = pin
            .point(PointSpace::Screen)
            .map_err(|err| CoreError::backend("ghostty sentinel point", err.to_string()))?
            .map(|point| point.y)
        else {
            return Ok(());
        };
        self.row_sentinel = Some(RowSentinel {
            pin,
            screen_y,
            alternate,
        });
        Ok(())
    }

    /// Runs `track_scrollback_origin`, logging a failure and dropping the pin so the next update invalidates old selections.
    fn refresh_scrollback_origin(&mut self, invalidate: bool) {
        if let Err(err) = self.track_scrollback_origin(invalidate) {
            eprintln!("owo-mux failed to track ghostty scrollback origin: {err}");
            self.row_sentinel = None;
        }
    }

    /// Returns the absolute scrollback position of the live viewport.
    fn current_scrollback(&self) -> Result<TerminalScrollback, CoreError> {
        let scrollbar = self
            .terminal
            .scrollbar()
            .map_err(|err| CoreError::backend("ghostty scrollbar", err.to_string()))?;
        Ok(TerminalScrollback {
            first_row: self.scrollback_origin,
            viewport_top: self.scrollback_origin.saturating_add(scrollbar.offset),
        })
    }

    /// Returns the cached one-row snapshot just above (`above`) or below the viewport captured by
    /// native `RenderState::set_overscan(Overscan { above: 1, below: 1 })` during the last `snapshot_shared()`,
    /// with real `RowId`s, or `None` past the scrollback top, below the live bottom, or on the alternate screen.
    pub fn viewport_edge_row(&self, above: bool) -> Result<Option<TerminalSnapshot>, CoreError> {
        Ok(if above {
            self.overscan_above.as_deref().cloned()
        } else {
            self.overscan_below.as_deref().cloned()
        })
    }

    /// Drains queued `libghostty-vt` events and translates non-signal events (title, PTY write, pwd, OSC 52, Mode 2026 RenderHold).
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
                GhosttyEvent::RenderHold(held) => {
                    if held {
                        self.render_hold_since.get_or_insert_with(Instant::now);
                    } else {
                        self.render_hold_since = None;
                    }
                }
                // State signals (BEL, OSC 9 / 9;4 / 777 / 133 / 7501) are emitted in exact
                // byte-stream order by `self.signal_scanner` so they never invert against OSC 7501/133.
                GhosttyEvent::Bell
                | GhosttyEvent::DesktopNotification { .. }
                | GhosttyEvent::ProgressReport { .. } => {}
            }
        }
    }
}

/// Returns `true` when `backing` exists and matches the `(cols, rows)` grid dimensions (`RULE-027`).
fn backing_matches_grid(
    backing: Option<&Arc<TerminalSnapshot>>,
    cols: u16,
    rows: u16,
    expected_cells: usize,
) -> bool {
    backing.is_some_and(|snapshot| {
        snapshot.cols == cols
            && snapshot.rows == rows
            && snapshot.row_meta.len() == usize::from(rows)
            && snapshot.cells.len() == expected_cells
    })
}

/// Flushes deferred ASCII spaces into `line` before appending a non-space glyph (`RULE-027`).
#[inline]
fn flush_pending_spaces(line: &mut String, pending_spaces: &mut usize) {
    if *pending_spaces > 0 {
        line.extend(std::iter::repeat_n(' ', *pending_spaces));
        *pending_spaces = 0;
    }
}

/// Converts a single cell's Unicode scalar and display width into a `CellGlyph`, returning `EMPTY` for zero-width spacers or NUL (`RULE-027`).
#[inline]
fn glyph_from_codepoint(codepoint: u32, display_width: u8) -> CellGlyph {
    if display_width == 0 || codepoint == 0 {
        CellGlyph::EMPTY
    } else {
        char::from_u32(codepoint).map_or(CellGlyph::EMPTY, CellGlyph::from_char)
    }
}

/// Reads trimmed UTF-8 text lines for viewport rows `[start_row, end_row)` using safe `CellIterator`, skipping overscan rows via `viewport_y()`.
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

    while let Some(row) = row_iteration.next() {
        let viewport_y = row
            .viewport_y()
            .map_err(|err| CoreError::backend("ghostty tail viewport_y", err.to_string()))?;
        let Ok(row_index) = usize::try_from(viewport_y) else {
            continue;
        };
        if row_index >= end_row {
            break;
        }
        if row_index < start_row {
            continue;
        }

        let trimmed = extract_row_text(cell_iter, row, &mut grapheme_buf)?;
        lines.push(trimmed);
    }

    Ok(lines)
}

/// Safe `CellIterator` row text extractor with repeated-cell fast-path and deferred space flushing.
fn extract_row_text(
    cell_iter: &mut CellIterator,
    row: &RowIteration<'_>,
    grapheme_buf: &mut String,
) -> Result<String, CoreError> {
    let mut line = String::new();
    let mut pending_spaces = 0usize;
    let mut prev_blank: Option<GhosttyCell> = None;
    let mut cell_iteration = cell_iter
        .update(row)
        .map_err(|err| CoreError::backend("ghostty tail cell iter", err.to_string()))?;

    while let Some(cell) = cell_iteration.next() {
        let raw_cell = cell
            .raw_cell()
            .map_err(|err| CoreError::backend("ghostty tail raw cell", err.to_string()))?;
        if prev_blank == Some(raw_cell) {
            pending_spaces += 1;
            continue;
        }
        let wide = raw_cell
            .wide()
            .map_err(|err| CoreError::backend("ghostty tail cell wide", err.to_string()))?;
        if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
            continue;
        }
        match raw_cell
            .content_tag()
            .map_err(|err| CoreError::backend("ghostty tail content_tag", err.to_string()))?
        {
            CellContentTag::Codepoint => {
                let codepoint = raw_cell
                    .codepoint()
                    .map_err(|err| CoreError::backend("ghostty tail codepoint", err.to_string()))?;
                match char::from_u32(codepoint) {
                    Some(' ' | '\0') | None => {
                        prev_blank = Some(raw_cell);
                        pending_spaces += 1;
                    }
                    Some(ch) => {
                        flush_pending_spaces(&mut line, &mut pending_spaces);
                        line.push(ch);
                    }
                }
            }
            CellContentTag::CodepointGrapheme => {
                grapheme_buf.clear();
                cell.graphemes_utf8(grapheme_buf).map_err(|err| {
                    CoreError::backend("ghostty tail cell graphemes", err.to_string())
                })?;
                if grapheme_buf.is_empty() {
                    pending_spaces += 1;
                } else {
                    flush_pending_spaces(&mut line, &mut pending_spaces);
                    line.push_str(grapheme_buf);
                }
            }
            CellContentTag::BgColorPalette | CellContentTag::BgColorRgb => {
                prev_blank = Some(raw_cell);
                pending_spaces += 1;
            }
        }
    }

    let trimmed_len = line.trim_end_matches(' ').len();
    line.truncate(trimmed_len);
    Ok(line)
}

/// Formats one row of `snapshot` into a right-trimmed UTF-8 string with zero allocation on blank rows.
fn format_snapshot_row_trimmed(snapshot: &TerminalSnapshot, row_idx: usize) -> String {
    let Some(row_cells) = snapshot.row_cells(row_idx) else {
        return String::new();
    };
    let mut line = String::new();
    let mut pending_spaces = 0usize;
    let mut inline_buf = [0u8; 4];
    for cell in row_cells {
        if cell.display_width == 0 {
            continue;
        }
        let text = snapshot.cell_text(cell, &mut inline_buf);
        if text.is_empty() || text == " " {
            pending_spaces += 1;
        } else {
            flush_pending_spaces(&mut line, &mut pending_spaces);
            line.push_str(text);
        }
    }
    let trimmed_len = line.trim_end_matches(' ').len();
    line.truncate(trimmed_len);
    line
}

/// Extracts up to `max_rows` bottom-most populated visible lines directly from a clean `TerminalSnapshot`.
fn tail_lines_from_snapshot(snapshot: &TerminalSnapshot, max_rows: usize) -> Vec<String> {
    let total_rows = snapshot.row_count();
    let Some((last_non_empty, last_line)) = (0..total_rows).rev().find_map(|row_idx| {
        let line = format_snapshot_row_trimmed(snapshot, row_idx);
        (!line.is_empty()).then_some((row_idx, line))
    }) else {
        return Vec::new();
    };
    let end = last_non_empty + 1;
    let start = end.saturating_sub(max_rows);
    let mut lines = Vec::with_capacity(end - start);
    for row_idx in start..last_non_empty {
        lines.push(format_snapshot_row_trimmed(snapshot, row_idx));
    }
    lines.push(last_line);
    lines
}

/// Extracts up to `max_rows` bottom-most populated visible lines from a live `Snapshot` without clearing dirty flags.
fn extract_tail_visible_lines_from_render_state<'a>(
    row_iter: &mut RowIterator,
    cell_iter: &mut CellIterator,
    snapshot: &'a Snapshot<'a>,
    rows: usize,
    max_rows: usize,
) -> Result<Vec<String>, CoreError> {
    let start_row = rows.saturating_sub(max_rows);
    let tail_lines = extract_row_range_text(row_iter, cell_iter, snapshot, start_row, rows)?;
    let trailing_empty = tail_lines
        .iter()
        .rev()
        .take_while(|line| line.is_empty())
        .count();

    if (trailing_empty == 0 && !tail_lines.is_empty()) || start_row == 0 {
        let end = tail_lines.len() - trailing_empty;
        return Ok(tail_lines[..end].to_vec());
    }

    if trailing_empty < tail_lines.len() {
        let populated_tail = &tail_lines[..tail_lines.len() - trailing_empty];
        let needed_upper = max_rows.saturating_sub(populated_tail.len());
        let upper_start = start_row.saturating_sub(needed_upper);
        let mut combined =
            extract_row_range_text(row_iter, cell_iter, snapshot, upper_start, start_row)?;
        combined.extend_from_slice(populated_tail);
        return Ok(combined);
    }

    let upper_lines = extract_row_range_text(row_iter, cell_iter, snapshot, 0, start_row)?;
    let Some(last_non_empty) = upper_lines.iter().rposition(|line| !line.is_empty()) else {
        return Ok(Vec::new());
    };
    let end = last_non_empty + 1;
    let start = end.saturating_sub(max_rows);
    Ok(upper_lines[start..end].to_vec())
}

/// Runs the in-app Debug benchmark suite with a fresh ghostty-vt terminal as its `vt_parse_throughput` parser.
pub fn run_ghostty_debug_benchmark_suite() -> Result<DebugBenchmarkSuiteReport, CoreError> {
    let mut vt = GhosttyTerminalBackend::new(TerminalSize::new(120, 40, 8, 19)?)?;
    Ok(run_debug_benchmark_suite(&mut vt))
}

impl GhosttyTerminalBackend {
    /// Cached bitmask of mouse tracking/encoding modes plus alternate-screen state for motion-dedup invalidation.
    ///
    /// Invalidated only when `feed_bytes` sees a DEC private mode (`ESC [ ?` / `0x9b ?`) or reset sequence,
    /// cutting normal PTY chunks from 9 FFI calls to 0.
    fn mouse_motion_mode_bits(&mut self) -> Result<u16, CoreError> {
        if let Some(bits) = self.cached_mouse_mode_bits {
            return Ok(bits);
        }
        const MOUSE_MODES: [Mode; 8] = [
            Mode::X10_MOUSE,
            Mode::NORMAL_MOUSE,
            Mode::BUTTON_MOUSE,
            Mode::ANY_MOUSE,
            Mode::UTF8_MOUSE,
            Mode::SGR_MOUSE,
            Mode::URXVT_MOUSE,
            Mode::SGR_PIXELS_MOUSE,
        ];
        #[cfg(test)]
        {
            self.mouse_mode_ffi_queries += 1;
        }
        let mut bits = 0_u16;
        for (idx, mode) in MOUSE_MODES.into_iter().enumerate() {
            if self
                .terminal
                .mode(mode)
                .map_err(|err| CoreError::backend("ghostty mouse mode query", err.to_string()))?
            {
                bits |= 1 << idx;
            }
        }
        if self.active_screen_is_alternate()? {
            bits |= 1 << 8;
        }
        self.cached_mouse_mode_bits = Some(bits);
        Ok(bits)
    }

    fn feed_bytes_preserve_or_clear_motion_dedup(&mut self) {
        if let Some((_, _, _, _, _, saved_mode_bits)) = self.last_motion_report
            && self.mouse_motion_mode_bits().ok() != Some(saved_mode_bits)
        {
            self.last_motion_report = None;
        }
    }
}

impl TerminalBackend for GhosttyTerminalBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        self.terminal.vt_write(bytes);
        if scan_may_change_mouse_modes(&mut self.vt_mode_prefix, bytes) {
            self.cached_mouse_mode_bits = None;
            self.feed_bytes_preserve_or_clear_motion_dedup();
        }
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
        self.refresh_scrollback_origin(false);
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
        self.render_hold_since = None;
        self.overscan_above = None;
        self.overscan_below = None;
        self.overscan_above_fp = RowFingerprint::default();
        self.overscan_below_fp = RowFingerprint::default();
        self.mouse_encoder.reset();
        self.refresh_scrollback_origin(true);
        Ok(())
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        self.snapshot_shared().map(|shared| (*shared).clone())
    }

    fn snapshot_shared(&mut self) -> Result<Arc<TerminalSnapshot>, CoreError> {
        if let Some(held_since) = self.render_hold_since {
            if held_since.elapsed() >= RENDER_HOLD_TIMEOUT {
                self.render_hold_since = None;
                if let Err(err) = self.terminal.set_mode(Mode::SYNC_OUTPUT, false) {
                    eprintln!("owo-mux failed to clear expired mode 2026 render hold: {err}");
                }
            } else if let Some(backing) = self.backing_snapshot.as_ref() {
                return Ok(Arc::clone(backing));
            }
        }

        let scrollback = self.current_scrollback()?;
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
        let overscan = snapshot
            .overscan()
            .map_err(|err| CoreError::backend("ghostty snapshot overscan", err.to_string()))?;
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
        let above_scrollback = TerminalScrollback {
            first_row: scrollback.first_row,
            viewport_top: scrollback.viewport_top.saturating_sub(1),
        };
        let below_scrollback = TerminalScrollback {
            first_row: scrollback.first_row,
            viewport_top: scrollback.viewport_top.saturating_add(u64::from(rows)),
        };

        if overscan.above == 0 {
            self.overscan_above = None;
            self.overscan_above_fp = RowFingerprint::default();
        }
        if overscan.below == 0 {
            self.overscan_below = None;
            self.overscan_below_fp = RowFingerprint::default();
        }

        let has_matching_backing =
            backing_matches_grid(self.backing_snapshot.as_ref(), cols, rows, expected_cells);
        let has_matching_overscan = (overscan.above == 0
            || self.overscan_above.as_ref().is_some_and(|s| s.cols == cols))
            && (overscan.below == 0
                || self.overscan_below.as_ref().is_some_and(|s| s.cols == cols));

        if dirty == Dirty::Clean
            && has_matching_backing
            && has_matching_overscan
            && !self.graphemes_need_compaction
            && let Some(backing) = self.backing_snapshot.as_mut()
        {
            if backing.cursor != cursor
                || backing.palette != palette
                || backing.scrollback != scrollback
            {
                let mutable = Arc::make_mut(backing);
                mutable.cursor = cursor;
                mutable.palette = palette;
                mutable.scrollback = scrollback;
            }
            if let Some(above) = self.overscan_above.as_mut() {
                above.palette = palette;
                above.scrollback = above_scrollback;
            }
            if let Some(below) = self.overscan_below.as_mut() {
                below.palette = palette;
                below.scrollback = below_scrollback;
            }
            return Ok(Arc::clone(backing));
        }

        let is_partial = dirty == Dirty::Partial && has_matching_backing && has_matching_overscan;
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
        target.scrollback = scrollback;

        let rows_i32 = i32::from(rows);
        let extraction_result: Result<(), CoreError> = (|| {
            let mut row_iteration = self
                .row_iter
                .update(&snapshot)
                .map_err(|err| CoreError::backend("ghostty row iter", err.to_string()))?;

            if is_partial {
                self.updated_rows_scratch.clear();
                while let Some((_raw_y, row)) = row_iteration.next_dirty() {
                    let viewport_y = row.viewport_y().map_err(|err| {
                        CoreError::backend("ghostty row viewport_y", err.to_string())
                    })?;
                    if viewport_y == -1 && overscan.above > 0 {
                        extract_overscan_row(
                            &mut self.cell_iter,
                            row,
                            cols,
                            palette,
                            above_scrollback,
                            &colors.palette,
                            self.bold_is_bright,
                            self.has_semantic_prompts,
                            &mut self.grapheme_scratch,
                            &self.row_fingerprints,
                            &mut self.next_row_generation,
                            &mut self.overscan_above,
                            &mut self.overscan_above_fp,
                        )?;
                        continue;
                    }
                    if viewport_y == rows_i32 && overscan.below > 0 {
                        extract_overscan_row(
                            &mut self.cell_iter,
                            row,
                            cols,
                            palette,
                            below_scrollback,
                            &colors.palette,
                            self.bold_is_bright,
                            self.has_semantic_prompts,
                            &mut self.grapheme_scratch,
                            &self.row_fingerprints,
                            &mut self.next_row_generation,
                            &mut self.overscan_below,
                            &mut self.overscan_below_fp,
                        )?;
                        continue;
                    }
                    let Ok(row_idx) = usize::try_from(viewport_y) else {
                        continue;
                    };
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
                        self.bold_is_bright,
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
                if let Some(above) = self.overscan_above.as_mut() {
                    above.palette = palette;
                    above.scrollback = above_scrollback;
                }
                if let Some(below) = self.overscan_below.as_mut() {
                    below.palette = palette;
                    below.scrollback = below_scrollback;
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
                let mut extracted_viewport_rows = 0usize;
                while let Some(row) = row_iteration.next() {
                    let viewport_y = row.viewport_y().map_err(|err| {
                        CoreError::backend("ghostty row viewport_y", err.to_string())
                    })?;
                    if viewport_y == -1 && overscan.above > 0 {
                        extract_overscan_row(
                            &mut self.cell_iter,
                            row,
                            cols,
                            palette,
                            above_scrollback,
                            &colors.palette,
                            self.bold_is_bright,
                            self.has_semantic_prompts,
                            &mut self.grapheme_scratch,
                            &self.row_fingerprints,
                            &mut self.next_row_generation,
                            &mut self.overscan_above,
                            &mut self.overscan_above_fp,
                        )?;
                        continue;
                    }
                    if viewport_y == rows_i32 && overscan.below > 0 {
                        extract_overscan_row(
                            &mut self.cell_iter,
                            row,
                            cols,
                            palette,
                            below_scrollback,
                            &colors.palette,
                            self.bold_is_bright,
                            self.has_semantic_prompts,
                            &mut self.grapheme_scratch,
                            &self.row_fingerprints,
                            &mut self.next_row_generation,
                            &mut self.overscan_below,
                            &mut self.overscan_below_fp,
                        )?;
                        continue;
                    }
                    let Ok(row_idx) = usize::try_from(viewport_y) else {
                        continue;
                    };
                    if row_idx >= rows_usize {
                        continue;
                    }
                    let fingerprint = extract_row_into_snapshot(
                        &mut self.cell_iter,
                        row,
                        row_idx,
                        cols_usize,
                        &colors.palette,
                        self.bold_is_bright,
                        self.has_semantic_prompts,
                        &mut self.grapheme_scratch,
                        &self.row_fingerprints,
                        &mut self.next_row_generation,
                        target,
                    )?;
                    if let Some(slot) = self.next_fingerprints_scratch.get_mut(row_idx) {
                        *slot = fingerprint;
                    }
                    extracted_viewport_rows = extracted_viewport_rows.max(row_idx + 1);
                }
                let mut row_idx = extracted_viewport_rows;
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
            self.overscan_above = None;
            self.overscan_below = None;
            self.overscan_above_fp = RowFingerprint::default();
            self.overscan_below_fp = RowFingerprint::default();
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

    /// Returns up to `max_rows` bottom-most populated visible lines without clearing `render_state` dirty flags.
    ///
    /// Reuses `backing_snapshot` directly when `dirty == Dirty::Clean` and grid dimensions match, and decodes
    /// viewport rows via safe `CellIterator` (skipping overscan rows via `viewport_y()`) otherwise.
    fn tail_visible_lines(&mut self, max_rows: usize) -> Result<Vec<String>, CoreError> {
        if max_rows == 0 {
            return Ok(Vec::new());
        }

        let snapshot = self
            .render_state
            .update(&self.terminal)
            .map_err(|err| CoreError::backend("ghostty tail render update", err.to_string()))?;
        let dirty = snapshot
            .dirty()
            .map_err(|err| CoreError::backend("ghostty tail snapshot dirty", err.to_string()))?;
        let cols = snapshot
            .cols()
            .map_err(|err| CoreError::backend("ghostty tail snapshot cols", err.to_string()))?;
        let rows = snapshot
            .rows()
            .map_err(|err| CoreError::backend("ghostty tail snapshot rows", err.to_string()))?;
        let cols_usize = usize::from(cols);
        let rows_usize = usize::from(rows);
        if rows_usize == 0 {
            return Ok(Vec::new());
        }
        let expected_cells = cols_usize.checked_mul(rows_usize).ok_or_else(|| {
            CoreError::backend("ghostty tail snapshot size", "grid cell count overflow")
        })?;

        if dirty == Dirty::Clean
            && !self.graphemes_need_compaction
            && backing_matches_grid(self.backing_snapshot.as_ref(), cols, rows, expected_cells)
            && let Some(backing) = self.backing_snapshot.as_ref()
        {
            return Ok(tail_lines_from_snapshot(backing, max_rows));
        }

        extract_tail_visible_lines_from_render_state(
            &mut self.row_iter,
            &mut self.cell_iter,
            &snapshot,
            rows_usize,
            max_rows,
        )
    }

    /// Extracts up to `max_lines` recent unwrapped plain-text lines across scrollback and active screen.
    ///
    /// Falls back cleanly to `tail_visible_lines` on alternate screens, empty scrollback, or oversized output.
    fn recent_text_lines(&mut self, max_lines: usize) -> Result<Vec<String>, CoreError> {
        if max_lines == 0 {
            return Ok(Vec::new());
        }
        let rows_usize = usize::from(self.size.rows());
        let cols = self.size.cols();
        if rows_usize == 0 || cols == 0 {
            return Ok(Vec::new());
        }
        let total_rows = self
            .terminal
            .total_rows()
            .map_err(|err| CoreError::backend("ghostty total rows", err.to_string()))?;
        if total_rows == 0 || self.active_screen_is_alternate()? {
            return self.tail_visible_lines(max_lines);
        }

        let Some(mut lines) =
            extract_recent_screen_lines(&self.terminal, total_rows, cols, max_lines)?
        else {
            return self.tail_visible_lines(max_lines);
        };

        if !self.viewport_is_active()? {
            let visible = self.tail_visible_lines(rows_usize)?;
            if !visible.is_empty() {
                let mut combined = visible;
                combined.append(&mut lines);
                return Ok(combined);
            }
        }
        Ok(lines)
    }

    fn scrollback_text(
        &mut self,
        start: TerminalScrollbackPoint,
        end: TerminalScrollbackPoint,
    ) -> Result<Option<String>, CoreError> {
        let screen_point = |point: TerminalScrollbackPoint| {
            point
                .row
                .checked_sub(self.scrollback_origin)
                .and_then(|y| u32::try_from(y).ok())
                .map(|y| PointCoordinate { x: point.col, y })
        };
        let (Some(start), Some(end)) = (screen_point(start), screen_point(end)) else {
            return Ok(None);
        };
        Ok(
            format_screen_text(&self.terminal, start, end, MAX_SCROLLBACK_COPY_BYTES)?
                .map(|text| text.trim_end_matches(['\n', '\r']).to_string()),
        )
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
        let motion_key = if !sgr_pixels && event.action == TerminalMouseAction::Motion {
            let mode_bits = self.mouse_motion_mode_bits()?;
            let key = (
                TerminalCellPoint {
                    col: clamped_col,
                    row: clamped_row,
                },
                event.button,
                event.modifiers.shift,
                event.modifiers.alt,
                event.modifiers.control,
                mode_bits,
            );
            if self.last_motion_report == Some(key) {
                return Ok(Vec::new());
            }
            Some(key)
        } else {
            self.last_motion_report = None;
            if !sgr_pixels {
                self.mouse_encoder.reset();
            }
            None
        };

        let (encoder_size, position) = if sgr_pixels {
            let screen_width = surface.width_px.max(1);
            let screen_height = surface.height_px.max(1);
            let pad_x = surface.padding_x_px.min(screen_width.saturating_sub(1) / 2);
            let pad_y = surface
                .padding_y_px
                .min(screen_height.saturating_sub(1) / 2);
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
        if let Some(motion_key) = motion_key
            && !encoded.is_empty()
        {
            self.last_motion_report = Some(motion_key);
        }
        Ok(encoded)
    }

    fn kitty_keyboard_flags(&self) -> Result<u8, CoreError> {
        self.terminal
            .kitty_keyboard_flags()
            .map(|flags| flags.bits())
            .map_err(|err| CoreError::backend("ghostty kitty keyboard flags", err.to_string()))
    }

    fn encode_key_event(
        &mut self,
        event: &TerminalKeyEvent,
        option_as_alt: bool,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        // Command shortcuts belong to OwO Mux / macOS and never go through Ghostty's key encoder.
        if event.input.modifiers.platform {
            return Ok(None);
        }

        // `set_options_from_terminal` resets `macos_option_as_alt` to `False`, so always apply it afterward.
        self.key_encoder.set_options_from_terminal(&self.terminal);
        self.key_encoder
            .set_macos_option_as_alt(if option_as_alt {
                GhosttyOptionAsAlt::True
            } else {
                GhosttyOptionAsAlt::False
            });

        let (physical_key, inferred_unshifted) =
            to_ghostty_key_and_unshifted(event.input.key.as_str());
        let unshifted = event.unshifted_codepoint.or(inferred_unshifted).unwrap_or('\0');
        let mods = to_ghostty_mods(event.input.modifiers);
        let (utf8_text, consumed_mods) =
            resolve_ghostty_key_utf8_and_consumed_mods(event, physical_key, option_as_alt);

        self.key_event
            .set_action(to_ghostty_key_action(event.action))
            .set_key(physical_key)
            .set_mods(mods)
            .set_consumed_mods(consumed_mods)
            .set_composing(event.composing)
            .set_unshifted_codepoint(unshifted)
            .set_utf8(utf8_text);

        let mut encoded = Vec::new();
        self.key_encoder
            .encode_to_vec(&self.key_event, &mut encoded)
            .map_err(|err| CoreError::backend("ghostty encode key event", err.to_string()))?;
        Ok((!encoded.is_empty()).then_some(encoded))
    }

    fn encode_paste(&self, text: &str) -> Result<Vec<u8>, CoreError> {
        let bracketed = self.bracketed_paste_enabled()?;
        if text.is_empty() && !bracketed {
            return Ok(Vec::new());
        }
        let mut data = text.as_bytes().to_vec();
        let mut buf = vec![0u8; data.len().saturating_add(16)];
        let written = match ghostty_paste::encode(&mut data, bracketed, &mut buf) {
            Ok(written) => written,
            Err(GhosttyError::OutOfSpace { required }) => {
                data.clear();
                data.extend_from_slice(text.as_bytes());
                buf.resize(required, 0);
                ghostty_paste::encode(&mut data, bracketed, &mut buf)
                    .map_err(|err| CoreError::backend("ghostty encode paste", err.to_string()))?
            }
            Err(err) => {
                return Err(CoreError::backend("ghostty encode paste", err.to_string()));
            }
        };
        buf.truncate(written);
        Ok(buf)
    }

    fn encode_focus_event(&self, focused: bool) -> Result<Option<Vec<u8>>, CoreError> {
        if !self.focus_reporting_enabled()? {
            return Ok(None);
        }
        let event = if focused {
            GhosttyFocusEvent::Gained
        } else {
            GhosttyFocusEvent::Lost
        };
        let mut buf = [0u8; 8];
        let written = event
            .encode(&mut buf)
            .map_err(|err| CoreError::backend("ghostty encode focus event", err.to_string()))?;
        Ok(Some(buf[..written].to_vec()))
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

    /// Applies `config` to the live terminal and drops cached rows; the scrollback origin is recounted at once, since a lower limit can prune rows.
    fn apply_terminal_config(&mut self, config: &TerminalVtConfig) {
        if let Err(err) = self
            .terminal
            .set_default_cursor_style(Some(to_ghostty_cursor_style(config.cursor_style)))
        {
            eprintln!("owo-mux failed to set ghostty default cursor style: {err}");
        }
        if let Err(err) = self.terminal.set_default_cursor_blink(config.cursor_blink) {
            eprintln!("owo-mux failed to set ghostty default cursor blink: {err}");
        }

        let mut palette = GhosttyPalette::default();
        for (idx, &rgb) in config.ansi_palette.iter().enumerate() {
            if let Ok(slot) = u8::try_from(idx) {
                palette.set(
                    PaletteIndex(slot),
                    to_ghostty_rgb(TerminalRgb::from_u32(rgb)),
                );
            }
        }
        for (&slot, &rgb) in &config.extended_palette_overrides {
            palette.set(
                PaletteIndex(slot),
                to_ghostty_rgb(TerminalRgb::from_u32(rgb)),
            );
        }
        if let Err(err) = self.terminal.set_default_color_palette(Some(palette)) {
            eprintln!("owo-mux failed to set ghostty default color palette: {err}");
        }
        if let Err(err) =
            self.terminal
                .set_default_fg_color(Some(to_ghostty_rgb(TerminalRgb::from_u32(
                    config.default_fg,
                ))))
        {
            eprintln!("owo-mux failed to set ghostty default fg color: {err}");
        }
        if let Err(err) =
            self.terminal
                .set_default_bg_color(Some(to_ghostty_rgb(TerminalRgb::from_u32(
                    config.default_bg,
                ))))
        {
            eprintln!("owo-mux failed to set ghostty default bg color: {err}");
        }
        if let Err(err) = self.terminal.set_default_cursor_color(
            config
                .cursor_color
                .map(|rgb| to_ghostty_rgb(TerminalRgb::from_u32(rgb))),
        ) {
            eprintln!("owo-mux failed to set ghostty default cursor color: {err}");
        }
        if let Err(err) = self
            .terminal
            .set_scrollback_max_bytes(Some(config.scrollback_limit_bytes))
        {
            eprintln!("owo-mux failed to set ghostty scrollback limit: {err}");
        }
        self.terminal
            .set_clipboard_write_policy(to_ghostty_clipboard_write_policy(
                config.clipboard_write_policy,
            ));
        self.terminal.set_color_scheme(Some(if config.is_light {
            GhosttyColorScheme::Light
        } else {
            GhosttyColorScheme::Dark
        }));

        self.bold_is_bright = config.bold_is_bright;
        self.render_hold_since = None;
        self.backing_snapshot = None;
        self.overscan_above = None;
        self.overscan_below = None;
        self.overscan_above_fp = RowFingerprint::default();
        self.overscan_below_fp = RowFingerprint::default();
        self.row_fingerprints.clear();
        self.graphemes_need_compaction = false;
        self.refresh_scrollback_origin(false);
    }
}

/// Maps core `TerminalCursorStyle` onto `ghostty_vt::terminal::CursorStyle`.
const fn to_ghostty_cursor_style(style: TerminalCursorStyle) -> GhosttyCursorStyle {
    match style {
        TerminalCursorStyle::Block => GhosttyCursorStyle::Block,
        TerminalCursorStyle::Bar => GhosttyCursorStyle::Bar,
        TerminalCursorStyle::Underline => GhosttyCursorStyle::Underline,
        TerminalCursorStyle::BlockHollow => GhosttyCursorStyle::BlockHollow,
    }
}

/// Maps core `TerminalClipboardWritePolicy` onto `ghostty_vt::terminal::ClipboardWritePolicy`.
const fn to_ghostty_clipboard_write_policy(
    policy: TerminalClipboardWritePolicy,
) -> GhosttyClipboardWritePolicy {
    match policy {
        TerminalClipboardWritePolicy::Allow => GhosttyClipboardWritePolicy::Allow,
        TerminalClipboardWritePolicy::Deny => GhosttyClipboardWritePolicy::Deny,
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

const fn to_ghostty_key_action(action: TerminalKeyAction) -> GhosttyKeyAction {
    match action {
        TerminalKeyAction::Press => GhosttyKeyAction::Press,
        TerminalKeyAction::Repeat => GhosttyKeyAction::Repeat,
        TerminalKeyAction::Release => GhosttyKeyAction::Release,
    }
}

/// Maps a normalized GPUI/core key identifier to `(ghostty_vt::key::Key, Option<unshifted_char>)`.
fn to_ghostty_key_and_unshifted(key: &str) -> (GhosttyKey, Option<char>) {
    match key {
        "a" | "A" => (GhosttyKey::A, Some('a')),
        "b" | "B" => (GhosttyKey::B, Some('b')),
        "c" | "C" => (GhosttyKey::C, Some('c')),
        "d" | "D" => (GhosttyKey::D, Some('d')),
        "e" | "E" => (GhosttyKey::E, Some('e')),
        "f" | "F" => (GhosttyKey::F, Some('f')),
        "g" | "G" => (GhosttyKey::G, Some('g')),
        "h" | "H" => (GhosttyKey::H, Some('h')),
        "i" | "I" => (GhosttyKey::I, Some('i')),
        "j" | "J" => (GhosttyKey::J, Some('j')),
        "k" | "K" => (GhosttyKey::K, Some('k')),
        "l" | "L" => (GhosttyKey::L, Some('l')),
        "m" | "M" => (GhosttyKey::M, Some('m')),
        "n" | "N" => (GhosttyKey::N, Some('n')),
        "o" | "O" => (GhosttyKey::O, Some('o')),
        "p" | "P" => (GhosttyKey::P, Some('p')),
        "q" | "Q" => (GhosttyKey::Q, Some('q')),
        "r" | "R" => (GhosttyKey::R, Some('r')),
        "s" | "S" => (GhosttyKey::S, Some('s')),
        "t" | "T" => (GhosttyKey::T, Some('t')),
        "u" | "U" => (GhosttyKey::U, Some('u')),
        "v" | "V" => (GhosttyKey::V, Some('v')),
        "w" | "W" => (GhosttyKey::W, Some('w')),
        "x" | "X" => (GhosttyKey::X, Some('x')),
        "y" | "Y" => (GhosttyKey::Y, Some('y')),
        "z" | "Z" => (GhosttyKey::Z, Some('z')),
        "0" | ")" => (GhosttyKey::Digit0, Some('0')),
        "1" | "!" => (GhosttyKey::Digit1, Some('1')),
        "2" | "@" => (GhosttyKey::Digit2, Some('2')),
        "3" | "#" => (GhosttyKey::Digit3, Some('3')),
        "4" | "$" => (GhosttyKey::Digit4, Some('4')),
        "5" | "%" => (GhosttyKey::Digit5, Some('5')),
        "6" | "^" => (GhosttyKey::Digit6, Some('6')),
        "7" | "&" => (GhosttyKey::Digit7, Some('7')),
        "8" | "*" => (GhosttyKey::Digit8, Some('8')),
        "9" | "(" => (GhosttyKey::Digit9, Some('9')),
        "`" | "~" => (GhosttyKey::Backquote, Some('`')),
        "-" | "_" => (GhosttyKey::Minus, Some('-')),
        "=" | "+" => (GhosttyKey::Equal, Some('=')),
        "[" | "{" => (GhosttyKey::BracketLeft, Some('[')),
        "]" | "}" => (GhosttyKey::BracketRight, Some(']')),
        "\\" | "|" => (GhosttyKey::Backslash, Some('\\')),
        ";" | ":" => (GhosttyKey::Semicolon, Some(';')),
        "'" | "\"" => (GhosttyKey::Quote, Some('\'')),
        "," | "<" => (GhosttyKey::Comma, Some(',')),
        "." | ">" => (GhosttyKey::Period, Some('.')),
        "/" | "?" => (GhosttyKey::Slash, Some('/')),
        "space" | " " => (GhosttyKey::Space, Some(' ')),
        "enter" | "return" => (GhosttyKey::Enter, None),
        "tab" => (GhosttyKey::Tab, None),
        "backspace" => (GhosttyKey::Backspace, None),
        "delete" => (GhosttyKey::Delete, None),
        "escape" | "esc" => (GhosttyKey::Escape, None),
        "up" => (GhosttyKey::ArrowUp, None),
        "down" => (GhosttyKey::ArrowDown, None),
        "left" => (GhosttyKey::ArrowLeft, None),
        "right" => (GhosttyKey::ArrowRight, None),
        "home" => (GhosttyKey::Home, None),
        "end" => (GhosttyKey::End, None),
        "pageup" => (GhosttyKey::PageUp, None),
        "pagedown" => (GhosttyKey::PageDown, None),
        "insert" => (GhosttyKey::Insert, None),
        "f1" => (GhosttyKey::F1, None),
        "f2" => (GhosttyKey::F2, None),
        "f3" => (GhosttyKey::F3, None),
        "f4" => (GhosttyKey::F4, None),
        "f5" => (GhosttyKey::F5, None),
        "f6" => (GhosttyKey::F6, None),
        "f7" => (GhosttyKey::F7, None),
        "f8" => (GhosttyKey::F8, None),
        "f9" => (GhosttyKey::F9, None),
        "f10" => (GhosttyKey::F10, None),
        "f11" => (GhosttyKey::F11, None),
        "f12" => (GhosttyKey::F12, None),
        "f13" => (GhosttyKey::F13, None),
        "f14" => (GhosttyKey::F14, None),
        "f15" => (GhosttyKey::F15, None),
        "f16" => (GhosttyKey::F16, None),
        "f17" => (GhosttyKey::F17, None),
        "f18" => (GhosttyKey::F18, None),
        "f19" => (GhosttyKey::F19, None),
        "f20" => (GhosttyKey::F20, None),
        "f21" => (GhosttyKey::F21, None),
        "f22" => (GhosttyKey::F22, None),
        "f23" => (GhosttyKey::F23, None),
        "f24" => (GhosttyKey::F24, None),
        "f25" => (GhosttyKey::F25, None),
        _ => {
            let mut chars = key.chars();
            let single = match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch),
                _ => None,
            };
            (GhosttyKey::Unidentified, single)
        }
    }
}

fn is_safe_ghostty_key_utf8(text: &str) -> bool {
    !text.is_empty()
        && !text.chars().any(|ch| {
            let cp = ch as u32;
            cp <= 0x1F || cp == 0x7F || (0xF700..=0xF8FF).contains(&cp)
        })
}

/// Resolves the UTF-8 text and `consumed_mods` passed to `ghostty_vt::key::Event`.
///
/// Omits C0 control bytes, macOS PUA function codes, and `Ctrl`/Option-as-Alt chords so
/// `libghostty-vt` derives control/Meta/Kitty sequences cleanly from the logical key and modifiers.
fn resolve_ghostty_key_utf8_and_consumed_mods(
    event: &TerminalKeyEvent,
    physical_key: GhosttyKey,
    option_as_alt: bool,
) -> (Option<String>, GhosttyMods) {
    let mods = event.input.modifiers;
    let is_named_non_text_key = matches!(
        physical_key,
        GhosttyKey::Enter
            | GhosttyKey::Tab
            | GhosttyKey::Backspace
            | GhosttyKey::Delete
            | GhosttyKey::Escape
            | GhosttyKey::ArrowUp
            | GhosttyKey::ArrowDown
            | GhosttyKey::ArrowLeft
            | GhosttyKey::ArrowRight
            | GhosttyKey::Home
            | GhosttyKey::End
            | GhosttyKey::PageUp
            | GhosttyKey::PageDown
            | GhosttyKey::Insert
            | GhosttyKey::F1
            | GhosttyKey::F2
            | GhosttyKey::F3
            | GhosttyKey::F4
            | GhosttyKey::F5
            | GhosttyKey::F6
            | GhosttyKey::F7
            | GhosttyKey::F8
            | GhosttyKey::F9
            | GhosttyKey::F10
            | GhosttyKey::F11
            | GhosttyKey::F12
            | GhosttyKey::F13
            | GhosttyKey::F14
            | GhosttyKey::F15
            | GhosttyKey::F16
            | GhosttyKey::F17
            | GhosttyKey::F18
            | GhosttyKey::F19
            | GhosttyKey::F20
            | GhosttyKey::F21
            | GhosttyKey::F22
            | GhosttyKey::F23
            | GhosttyKey::F24
            | GhosttyKey::F25
    );
    if is_named_non_text_key || mods.control {
        return (None, GhosttyMods::empty());
    }
    if mods.alt && option_as_alt {
        // When macOS Option acts as Alt, omit Option-composed glyphs (e.g. `∫` for Opt+B)
        // so libghostty-vt encodes ESC+b / Kitty Alt+b from the logical key and unshifted codepoint.
        return (None, GhosttyMods::empty());
    }

    let utf8 = event
        .input
        .key_char
        .as_deref()
        .filter(|text| is_safe_ghostty_key_utf8(text))
        .map(str::to_string)
        .or_else(|| {
            if physical_key == GhosttyKey::Space {
                Some(" ".to_string())
            } else {
                let mut chars = event.input.key.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) if is_safe_ghostty_key_utf8(event.input.key.as_str()) => {
                        if mods.shift {
                            Some(ch.to_ascii_uppercase().to_string())
                        } else {
                            Some(ch.to_string())
                        }
                    }
                    _ => None,
                }
            }
        });

    let mut consumed = GhosttyMods::empty();
    if utf8.is_some() {
        if mods.shift {
            consumed |= GhosttyMods::SHIFT;
        }
        if mods.alt && !option_as_alt {
            consumed |= GhosttyMods::ALT;
        }
    }
    (utf8, consumed)
}

/// Maximum UTF-8 byte length extracted for one OSC 133 command output block (1 MiB bounds clipboard memory against huge scrollback dumps).
const MAX_OUTPUT_BLOCK_BYTES: usize = 1024 * 1024;
/// Initial buffer size in bytes for `Terminal::format_selection_buf` before retrying up to `MAX_OUTPUT_BLOCK_BYTES` (4 KiB covers typical command output in one pass).
const OUTPUT_BLOCK_INITIAL_BUF_BYTES: usize = 4 * 1024;
/// Initial buffer size in bytes for formatting recent scrollback + viewport text for `Cmd+K` search (16 KiB covers ~200 typical terminal lines in one pass) (`PROG-051`).
const RECENT_TEXT_INITIAL_BUF_BYTES: usize = 16 * 1024;
/// Maximum UTF-8 byte length formatted for one Session's recent terminal text snapshot (256 KiB prevents huge wrapped lines from stalling `Cmd+K` open) (`PROG-051`).
const MAX_RECENT_TEXT_BYTES: usize = 256 * 1024;
/// Maximum UTF-8 bytes copied from one scrollback selection (above the ~10 MB default scrollback, so real selections never hit it).
const MAX_SCROLLBACK_COPY_BYTES: usize = 32 * 1024 * 1024;

/// Clamps non-finite or negative pixel coordinates to `0.0` before passing them to `libghostty-vt`.
fn sanitize_pixel_coordinate(coord: f32) -> f32 {
    if coord.is_finite() && coord > 0.0 {
        coord
    } else {
        0.0
    }
}

/// Summary flags accumulated while decoding one row's cells into `TerminalSnapshot`.
struct DecodedRowSummary {
    /// Number of columns written from `libghostty-vt` before trailing blank padding.
    cols_written: usize,
    /// True if any cell in the row has a background color or inverse attribute.
    has_bg_or_inverse: bool,
    /// True if any cell in the row interned a multi-scalar grapheme cluster.
    has_graphemes: bool,
    /// Running 64-bit word-level row content fingerprint after all decoded columns.
    content_hash: u64,
}

/// Extracts one overscan row (`viewport_y == -1` or `rows`) into a cached 1-row `TerminalSnapshot` with its real `RowId`.
#[allow(clippy::too_many_arguments)]
fn extract_overscan_row<'r>(
    cell_iter: &'r mut CellIterator,
    row: &'r RowIteration<'r>,
    cols: u16,
    palette: TerminalPalette,
    scrollback: TerminalScrollback,
    palette_256: &[RgbColor; 256],
    bold_is_bright: bool,
    has_semantic_prompts: bool,
    grapheme_scratch: &mut String,
    prev_fingerprints: &[RowFingerprint],
    next_row_generation: &mut u64,
    slot: &mut Option<Box<TerminalSnapshot>>,
    fp_slot: &mut RowFingerprint,
) -> Result<(), CoreError> {
    let mut edge = TerminalSnapshot::blank(cols, 1);
    edge.palette = palette;
    edge.scrollback = scrollback;
    let fp = extract_row_into_snapshot(
        cell_iter,
        row,
        0,
        usize::from(cols),
        palette_256,
        bold_is_bright,
        has_semantic_prompts,
        grapheme_scratch,
        prev_fingerprints,
        next_row_generation,
        &mut edge,
    )?;
    *slot = Some(Box::new(edge));
    *fp_slot = fp;
    Ok(())
}

/// Extracts one dirty `libghostty-vt` row into `target` via safe `CellIterator` decoding.
#[allow(clippy::too_many_arguments)]
fn extract_row_into_snapshot<'r>(
    cell_iter: &'r mut CellIterator,
    row: &'r RowIteration<'r>,
    row_idx: usize,
    cols_usize: usize,
    palette_256: &[RgbColor; 256],
    bold_is_bright: bool,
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
    let row_is_styled = raw_row
        .is_styled()
        .map_err(|err| CoreError::backend("ghostty row styled", err.to_string()))?;

    let row_start = row_idx
        .checked_mul(cols_usize)
        .ok_or_else(|| CoreError::backend("ghostty row offset", "row cell offset overflow"))?;
    let initial_hash = fold_u64(ROW_HASH_MULTIPLIER, u64::from(wrapped));

    let summary = extract_row_cells(
        cell_iter,
        row,
        row_start,
        cols_usize,
        palette_256,
        bold_is_bright,
        row_is_styled,
        has_semantic_prompts,
        grapheme_scratch,
        initial_hash,
        target,
    )?;

    let mut content_hash = summary.content_hash;
    let mut col_idx = summary.cols_written;
    while col_idx < cols_usize {
        content_hash = fold_blank_cell_hash(content_hash);
        if let Some(slot) = row_start
            .checked_add(col_idx)
            .and_then(|idx| target.cells.get_mut(idx))
        {
            *slot = TerminalCell::blank();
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
            has_bg_or_inverse: summary.has_bg_or_inverse,
            has_graphemes: summary.has_graphemes,
        };
    }

    Ok(RowFingerprint {
        row_id,
        content_hash,
        generation: row_generation,
    })
}

/// Safe `CellIterator` row cell decoder with row-level style gating and repeated-cell fast-path.
#[allow(clippy::too_many_arguments)]
fn extract_row_cells(
    cell_iter: &mut CellIterator,
    row: &RowIteration<'_>,
    row_start: usize,
    cols_usize: usize,
    palette_256: &[RgbColor; 256],
    bold_is_bright: bool,
    row_is_styled: bool,
    has_semantic_prompts: bool,
    grapheme_scratch: &mut String,
    mut content_hash: u64,
    target: &mut TerminalSnapshot,
) -> Result<DecodedRowSummary, CoreError> {
    let mut cell_iteration = cell_iter
        .update(row)
        .map_err(|err| CoreError::backend("ghostty cell iter", err.to_string()))?;

    let mut cached_style: Option<(GhosttyStyleId, TerminalCellStyle)> = None;
    let mut prev_blank: Option<GhosttyCell> = None;
    let mut has_bg_or_inverse = false;
    let mut has_graphemes = false;
    let mut col_idx = 0usize;

    while let Some(cell) = cell_iteration.next() {
        if col_idx >= cols_usize {
            break;
        }
        let raw_cell = cell
            .raw_cell()
            .map_err(|err| CoreError::backend("ghostty raw cell", err.to_string()))?;
        if prev_blank == Some(raw_cell) {
            content_hash = fold_blank_cell_hash(content_hash);
            if let Some(slot) = row_start
                .checked_add(col_idx)
                .and_then(|idx| target.cells.get_mut(idx))
            {
                *slot = TerminalCell::blank();
            }
            col_idx += 1;
            continue;
        }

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

        let content_tag = raw_cell
            .content_tag()
            .map_err(|err| CoreError::backend("ghostty cell content_tag", err.to_string()))?;
        let (glyph, bg_only_color) = match content_tag {
            CellContentTag::Codepoint => {
                let codepoint = raw_cell
                    .codepoint()
                    .map_err(|err| CoreError::backend("ghostty cell codepoint", err.to_string()))?;
                (glyph_from_codepoint(codepoint, display_width), None)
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
                let rgb = raw_cell
                    .bg_color_rgb()
                    .map_err(|err| CoreError::backend("ghostty cell bg_rgb", err.to_string()))?;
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
        };

        let mut style = if !row_is_styled {
            TerminalCellStyle::default()
        } else {
            let style_id = raw_cell
                .style_id()
                .map_err(|err| CoreError::backend("ghostty cell style_id", err.to_string()))?;
            match cached_style {
                Some((prev_id, prev_style)) if prev_id == style_id => prev_style,
                _ => {
                    let has_styling = raw_cell.has_styling().map_err(|err| {
                        CoreError::backend("ghostty cell has_styling", err.to_string())
                    })?;
                    let resolved_style = if has_styling {
                        let raw_style = cell.style().map_err(|err| {
                            CoreError::backend("ghostty cell style", err.to_string())
                        })?;
                        resolve_ghostty_style(&raw_style, palette_256, bold_is_bright)
                    } else {
                        TerminalCellStyle::default()
                    };
                    cached_style = Some((style_id, resolved_style));
                    resolved_style
                }
            }
        };
        if let Some(bg) = bg_only_color {
            style.bg = Some(bg);
        }

        has_bg_or_inverse |= style.has_bg_or_inverse();
        has_graphemes |= glyph.is_grapheme_cluster();
        let term_cell = TerminalCell {
            glyph,
            style,
            display_width,
            semantic_content,
        };
        if content_tag == CellContentTag::Codepoint && term_cell == TerminalCell::blank() {
            prev_blank = Some(raw_cell);
            content_hash = fold_blank_cell_hash(content_hash);
        } else {
            content_hash = fold_cell_hash(content_hash, &term_cell, target);
        }
        if let Some(slot) = row_start
            .checked_add(col_idx)
            .and_then(|idx| target.cells.get_mut(idx))
        {
            *slot = term_cell;
        }
        col_idx += 1;
    }

    Ok(DecodedRowSummary {
        cols_written: col_idx,
        has_bg_or_inverse,
        has_graphemes,
        content_hash,
    })
}

/// Converts a `ghostty_vt::render::Cursor` into a core `TerminalCursor`, preserving visual style, blink state, and wide-tail placement.
const fn cursor_from_ghostty(cursor: ghostty_vt::render::Cursor) -> TerminalCursor {
    let style = match cursor.visual_style {
        CursorVisualStyle::Block => TerminalCursorStyle::Block,
        CursorVisualStyle::Bar => TerminalCursorStyle::Bar,
        CursorVisualStyle::Underline => TerminalCursorStyle::Underline,
        CursorVisualStyle::BlockHollow => TerminalCursorStyle::BlockHollow,
        _ => TerminalCursorStyle::Block,
    };
    match cursor.viewport {
        Some(viewport) => TerminalCursor {
            col: viewport.x,
            row: viewport.y,
            visible: cursor.visible,
            style,
            blinking: cursor.blinking,
            at_wide_tail: viewport.at_wide_tail,
        },
        None => TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
            style,
            blinking: cursor.blinking,
            at_wide_tail: false,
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

/// Resolves a `ghostty_vt::style::Style` against the active 256-color palette, optionally promoting bold ANSI `0..=7` foregrounds to `8..=15`.
fn resolve_ghostty_style(
    style: &GhosttyStyle,
    palette: &[RgbColor; 256],
    bold_is_bright: bool,
) -> TerminalCellStyle {
    let fg_color = if bold_is_bright && style.bold {
        match style.fg_color {
            StyleColor::Palette(idx) if idx.0 < 8 => StyleColor::Palette(PaletteIndex(idx.0 + 8)),
            other => other,
        }
    } else {
        style.fg_color
    };
    TerminalCellStyle {
        fg: resolve_style_color(fg_color, palette),
        bg: resolve_style_color(style.bg_color, palette),
        bold: style.bold,
        faint: style.faint,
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
/// Faint packs into bit 7 of the width byte, which `display_width` (0..=2) never uses.
#[inline]
fn fold_cell_hash(mut hash: u64, cell: &TerminalCell, snapshot: &TerminalSnapshot) -> u64 {
    let flags = u64::from(cell.display_width)
        | (u64::from(cell.style.faint) << 7)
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

/// Folds a blank unstyled narrow cell (`TerminalCell::blank()`) into the row content fingerprint in two `fold_u64` ops.
#[inline]
const fn fold_blank_cell_hash(hash: u64) -> u64 {
    fold_u64(fold_u64(hash, BLANK_CELL_HASH_FLAGS), 0)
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

/// Formats up to the last `max_lines` screen rows (scrollback + active area) as plain unwrapped lines.
///
/// Returns `Ok(None)` when coordinates overflow `u32`, grid refs are unavailable, or formatted output exceeds `MAX_RECENT_TEXT_BYTES`.
fn extract_recent_screen_lines(
    terminal: &Terminal,
    total_rows: usize,
    cols: u16,
    max_lines: usize,
) -> Result<Option<Vec<String>>, CoreError> {
    if total_rows == 0 || cols == 0 || max_lines == 0 {
        return Ok(Some(Vec::new()));
    }
    let start_y = total_rows.saturating_sub(max_lines);
    let end_y = total_rows.saturating_sub(1);
    let (Ok(start_y_u32), Ok(end_y_u32)) = (u32::try_from(start_y), u32::try_from(end_y)) else {
        return Ok(None);
    };
    let Some(text) = format_screen_text(
        terminal,
        PointCoordinate {
            x: 0,
            y: start_y_u32,
        },
        PointCoordinate {
            x: cols.saturating_sub(1),
            y: end_y_u32,
        },
        MAX_RECENT_TEXT_BYTES,
    )?
    else {
        return Ok(None);
    };
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        let _ = lines.pop();
    }
    if lines.len() > max_lines {
        let start = lines.len().saturating_sub(max_lines);
        lines.drain(..start);
    }
    Ok(Some(lines))
}

/// Formats screen cells `start..=end` (scrollback + active area) as plain text with soft wraps joined and line ends trimmed.
///
/// Returns `Ok(None)` when either point is outside the screen or the text exceeds `max_bytes`.
fn format_screen_text(
    terminal: &Terminal,
    start: PointCoordinate,
    end: PointCoordinate,
    max_bytes: usize,
) -> Result<Option<String>, CoreError> {
    let start_ref = match terminal.grid_ref(Point::Screen(start)) {
        Ok(grid_ref) => grid_ref,
        Err(GhosttyError::InvalidValue) => return Ok(None),
        Err(err) => {
            return Err(CoreError::backend(
                "ghostty screen text start ref",
                err.to_string(),
            ));
        }
    };
    let end_ref = match terminal.grid_ref(Point::Screen(end)) {
        Ok(grid_ref) => grid_ref,
        Err(GhosttyError::InvalidValue) => return Ok(None),
        Err(err) => {
            return Err(CoreError::backend(
                "ghostty screen text end ref",
                err.to_string(),
            ));
        }
    };
    let selection = Selection::new(start_ref, end_ref, false);
    let mut buf = vec![0u8; RECENT_TEXT_INITIAL_BUF_BYTES];
    let make_options = || {
        FormatOptions::new()
            .with_emit_format(Format::Plain)
            .with_unwrap(true)
            .with_trim(true)
            .with_selection(&selection)
    };
    let len = match terminal.format_selection_buf(make_options(), &mut buf) {
        Ok(Some(len)) => len,
        Ok(None) => return Ok(Some(String::new())),
        Err(GhosttyError::OutOfSpace { required }) => {
            if required == 0 || required > max_bytes {
                return Ok(None);
            }
            buf.resize(required, 0);
            match terminal.format_selection_buf(make_options(), &mut buf) {
                Ok(Some(len)) => len,
                Ok(None) => return Ok(Some(String::new())),
                Err(err) => {
                    return Err(CoreError::backend(
                        "ghostty screen text format retry",
                        err.to_string(),
                    ));
                }
            }
        }
        Err(err) => {
            return Err(CoreError::backend(
                "ghostty screen text format",
                err.to_string(),
            ));
        }
    };
    Ok(buf
        .get(..len)
        .map(|slice| String::from_utf8_lossy(slice).into_owned()))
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
                        faint: raw_style.faint,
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

    /// Only faint differs from the plain row, so the row generation must still bump for cached rows to repaint dimmed.
    #[test]
    fn ghostty_faint_sgr_reaches_snapshot_and_clears_after_reset() -> Result<(), CoreError> {
        let size = TerminalSize::new(16, 2, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;
        backend.feed_bytes(b"ghost ok")?;
        let plain = snapshot_and_assert_parity(&mut backend, "plain")?;
        assert!(!plain.cell(0, 0).is_some_and(|cell| cell.style.faint));
        let plain_generation = plain.row_meta[0].row_generation;
        drop(plain);

        backend.feed_bytes(b"\r\x1b[2mghost\x1b[0m ok")?;
        let snap = snapshot_and_assert_parity(&mut backend, "faint-repaint")?;
        let faint_at = |col| snap.cell(0, col).map(|cell| cell.style.faint);
        assert_eq!(
            (0..5).map(faint_at).collect::<Vec<_>>(),
            vec![Some(true); 5]
        );
        assert_eq!(faint_at(6), Some(false));
        assert_ne!(snap.row_meta[0].row_generation, plain_generation);
        Ok(())
    }

    #[test]
    fn ghostty_safe_cell_iter_matches_reference_across_styles_palettes_rgb_wide_graphemes_and_osc133()
    -> Result<(), CoreError> {
        let size = TerminalSize::new(40, 10, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;

        backend.feed_bytes(
            concat!(
                "\x1b]133;A\x07\x1b[1;32muser@host\x1b[0m:\x1b[34m~\x1b[0m$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\n",
                "\x1b[1;3;4;7;8;38;5;208;48;5;24mflags+256\x1b[0m plain \x1b[38;2;12;34;56;48;2;98;76;54mrgb\x1b[0m\r\n",
                "\x1b[48;2;255;0;128m   \x1b[48;5;196m   \x1b[0m   \x1b[42m \x1b[0m\r\n",
                "\x1b[31mA\x1b[0m \x1b[32mB\x1b[0m \x1b[31mA\x1b[0m   \x1b[31mA\x1b[0m\r\n",
                "CJK: 日本語テスト and emoji: 👩\u{200D}🚀 e\u{0301}\r\n",
                "123456789012345678901234567890123456789漢\r\n",
                "\x1b[1;38;2;200;150;100mstyled-cluster: 👨\u{200D}👩\u{200D}👧\u{200D}👦\x1b[0m\r\n",
                "\x1b]133;D;0\x07"
            )
            .as_bytes(),
        )?;

        let snap = snapshot_and_assert_parity(&mut backend, "safe-cell-iter-comprehensive")?;
        assert_eq!(
            snap.cell(0, 0).map(|cell| cell.semantic_content),
            Some(CellSemanticContent::Prompt)
        );
        assert_eq!(
            snap.cell(0, 13).map(|cell| cell.semantic_content),
            Some(CellSemanticContent::Input)
        );

        let blank_snap = TerminalSnapshot::blank(1, 1);
        assert_eq!(
            fold_blank_cell_hash(ROW_HASH_MULTIPLIER),
            fold_cell_hash(ROW_HASH_MULTIPLIER, &TerminalCell::blank(), &blank_snap)
        );

        Ok(())
    }

    #[test]
    fn ghostty_tail_visible_lines_clean_and_dirty_paths_match_and_preserve_dirty_state()
    -> Result<(), CoreError> {
        let size = TerminalSize::new(40, 12, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;

        assert_eq!(backend.tail_visible_lines(0)?, Vec::<String>::new());
        assert_eq!(backend.tail_visible_lines(5)?, Vec::<String>::new());

        backend.feed_bytes(
            concat!(
                "row-0 plain\r\n",
                "row-1 wide 漢字 and e\u{0301}\r\n",
                "\x1b[48;2;10;20;30m   \x1b[0m\r\n",
                "row-3 \x1b[8mhidden\x1b[0m non-empty   \r\n",
                "123456789012345678901234567890123456789漢\r\n"
            )
            .as_bytes(),
        )?;

        let dirty_tail = backend.tail_visible_lines(8)?;
        assert_eq!(
            dirty_tail,
            vec![
                "row-0 plain".to_string(),
                "row-1 wide 漢字 and e\u{0301}".to_string(),
                String::new(),
                "row-3 hidden non-empty".to_string(),
                "123456789012345678901234567890123456789".to_string(),
                "漢".to_string(),
            ]
        );

        let _snap = snapshot_and_assert_parity(&mut backend, "after-dirty-tail-preserves-dirty")?;

        let clean_tail = backend.tail_visible_lines(8)?;
        assert_eq!(clean_tail, dirty_tail);

        let clean_tail_capped = backend.tail_visible_lines(2)?;
        assert_eq!(
            clean_tail_capped,
            vec![
                "123456789012345678901234567890123456789".to_string(),
                "漢".to_string(),
            ]
        );

        backend.feed_bytes(b"\x1b[11;1Hbottom-populated")?;
        let dirty_bottom_first = backend.tail_visible_lines(4)?;
        let dirty_bottom_second = backend.tail_visible_lines(4)?;
        assert_eq!(dirty_bottom_first, dirty_bottom_second);
        let _snap2 = snapshot_and_assert_parity(&mut backend, "after-bottom-dirty-tail")?;
        let clean_bottom = backend.tail_visible_lines(4)?;
        assert_eq!(clean_bottom, dirty_bottom_first);
        assert_eq!(
            clean_bottom,
            vec![
                String::new(),
                String::new(),
                String::new(),
                "bottom-populated".to_string(),
            ]
        );

        let mut scroll_payload = String::new();
        for idx in 0..20 {
            scroll_payload.push_str(&format!("\r\nscroll-line-{idx:02}"));
        }
        backend.feed_bytes(scroll_payload.as_bytes())?;
        let _snap_bottom = snapshot_and_assert_parity(&mut backend, "tail-scroll-bottom")?;
        assert_eq!(
            backend.tail_visible_lines(2)?,
            vec!["scroll-line-18".to_string(), "scroll-line-19".to_string()]
        );
        backend.scroll_viewport(TerminalScroll::Top)?;
        let scrolled_top_tail = backend.tail_visible_lines(2)?;
        assert_ne!(
            scrolled_top_tail,
            vec!["scroll-line-18".to_string(), "scroll-line-19".to_string()]
        );
        let _snap_top = snapshot_and_assert_parity(&mut backend, "tail-scroll-top")?;
        assert_eq!(backend.tail_visible_lines(2)?, scrolled_top_tail);

        Ok(())
    }

    /// Copies `selection` the way `Cmd+C` does: from `snapshot` when visible, else from Ghostty scrollback.
    fn copy_anchored(
        backend: &mut impl TerminalBackend,
        snapshot: &TerminalSnapshot,
        selection: owo_mux_core::AnchoredSelection,
    ) -> Result<Option<String>, CoreError> {
        crate::terminal_canvas::resolve_anchored_copy_text(
            Some(snapshot),
            Some(selection),
            |start, end| backend.scrollback_text(start, end),
        )
    }

    /// Runs through `AppTerminalBackend` so the forward is covered; styles and the scrollback position must match the row once it scrolls in.
    #[test]
    fn viewport_edge_row_reads_the_row_past_each_viewport_edge() -> Result<(), CoreError> {
        let mut backend =
            crate::app_adapters::AppTerminalBackend::new_live(TerminalSize::new(20, 4, 8, 16)?)?;
        for idx in 0..12 {
            let line = format!("\x1b[31mline-{idx}\x1b[0m \x1b[48;5;4m日\x1b[0m e\u{301}\r\n");
            backend.feed_bytes(line.as_bytes())?;
        }
        assert_eq!(
            backend.viewport_edge_row(false)?,
            None,
            "nothing below the live bottom"
        );
        backend.scroll_viewport(TerminalScroll::Delta(-3))?;
        let viewport = backend.snapshot_shared()?;
        let edge_text = |above: bool| -> Result<Option<(String, u64)>, CoreError> {
            Ok(backend
                .viewport_edge_row(above)?
                .map(|row| (row.row_text_trimmed(0), row.scrollback.viewport_top)))
        };
        let top = viewport.scrollback.viewport_top;
        let text = |idx: u8| format!("line-{idx} 日 e\u{301}");
        assert_eq!(viewport.row_text_trimmed(0), text(6));
        assert_eq!(edge_text(true)?, Some((text(5), top - 1)));
        assert_eq!(edge_text(false)?, Some((text(10), top + 4)));

        let above = backend
            .viewport_edge_row(true)?
            .ok_or_else(|| CoreError::backend("test", "row above must exist"))?;
        assert_eq!(above.rows, 1);
        assert_eq!(above.cols, viewport.cols);
        backend.scroll_viewport(TerminalScroll::Delta(-1))?;
        let scrolled = backend.snapshot_shared()?;
        let rendered = |snapshot: &TerminalSnapshot| -> Vec<(String, TerminalCellStyle, u8)> {
            snapshot
                .row_cells(0)
                .unwrap_or_default()
                .iter()
                .map(|cell| {
                    let mut buf = [0u8; 4];
                    let text = snapshot.cell_text(cell, &mut buf).to_string();
                    (text, cell.style, cell.display_width)
                })
                .collect()
        };
        assert_eq!(
            rendered(&above),
            rendered(&scrolled),
            "text, styles and widths match the real row"
        );
        let above_row_id = above
            .row_meta(0)
            .map(|meta| meta.row_id)
            .unwrap_or(ABSENT_ROW_ID);
        assert_ne!(
            above_row_id, ABSENT_ROW_ID,
            "native overscan row must carry a real RowId"
        );
        assert_eq!(
            Some(above_row_id),
            scrolled.row_meta(0).map(|meta| meta.row_id),
            "overscan RowId must match the row once scrolled into the viewport"
        );
        assert!(
            above
                .row_meta(0)
                .is_some_and(|meta| meta.has_bg_or_inverse && meta.has_graphemes)
        );

        backend.scroll_viewport(TerminalScroll::Top)?;
        let _ = backend.snapshot_shared()?;
        assert_eq!(
            backend.viewport_edge_row(true)?,
            None,
            "nothing above the scrollback top"
        );
        assert!(backend.viewport_edge_row(false)?.is_some());

        backend.feed_bytes(b"\x1b[?1049h")?;
        let _ = backend.snapshot_shared()?;
        assert_eq!(
            backend.viewport_edge_row(true)?,
            None,
            "alt screen has no scrollback"
        );
        assert_eq!(backend.viewport_edge_row(false)?, None);
        Ok(())
    }

    /// Runs through `AppTerminalBackend`, so a missing `scrollback_text` forward fails here; also copies a drag spanning more than one screen.
    #[test]
    fn anchored_selection_copies_original_text_after_new_output_and_scrolling()
    -> Result<(), CoreError> {
        use owo_mux_core::{AnchoredSelection, TerminalSelection, TerminalSelectionMode};

        let mut backend =
            crate::app_adapters::AppTerminalBackend::new_live(TerminalSize::new(20, 6, 8, 16)?)?;
        for idx in 0..4 {
            backend.feed_bytes(format!("pinned-{idx}\r\n").as_bytes())?;
        }
        let before = backend.snapshot_shared()?;
        let selection = AnchoredSelection::from_viewport(
            TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 1 },
                TerminalCellPoint { col: 7, row: 1 },
                TerminalSelectionMode::Character,
            ),
            before.scrollback,
        );
        assert_eq!(
            copy_anchored(&mut backend, &before, selection)?.as_deref(),
            Some("pinned-1")
        );

        for idx in 0..40 {
            backend.feed_bytes(format!("noise-{idx}\r\n").as_bytes())?;
        }
        let after = backend.snapshot_shared()?;
        assert_ne!(after.row_text_trimmed(1), "pinned-1");
        assert_eq!(selection.to_viewport(&after), None);
        assert_eq!(
            copy_anchored(&mut backend, &after, selection)?.as_deref(),
            Some("pinned-1"),
            "copy must return the highlighted text even after output scrolled it away"
        );

        backend.scroll_viewport(TerminalScroll::Top)?;
        let top = backend.snapshot_shared()?;
        let projected = selection.to_viewport(&top).ok_or_else(|| {
            CoreError::backend("test", "selection must project at scrollback top")
        })?;
        assert_eq!(
            owo_mux_core::extract_selected_text(&top, &projected),
            "pinned-1"
        );

        let multi_screen = AnchoredSelection {
            anchor: selection.anchor,
            focus: owo_mux_core::TerminalScrollbackPoint {
                row: top.scrollback.viewport_top + 12,
                col: 19,
            },
            mode: TerminalSelectionMode::Character,
        };
        let copied = copy_anchored(&mut backend, &after, multi_screen)?.unwrap_or_default();
        assert!(
            copied.starts_with("pinned-1\npinned-2\npinned-3\nnoise-0\n"),
            "multi-screen copy: {copied:?}"
        );
        Ok(())
    }

    /// Covers a single feed larger than the whole scrollback (it prunes the sentinel pin itself: evict, not misplace) and resize reflow.
    #[test]
    fn anchored_selection_reads_as_evicted_once_scrollback_drops_its_rows() -> Result<(), CoreError>
    {
        use owo_mux_core::{
            AnchoredSelection, TerminalSelection, TerminalSelectionMode, TerminalSettings,
            ThemeColors,
        };

        let mut backend = GhosttyTerminalBackend::new(TerminalSize::new(20, 6, 8, 16)?)?;
        backend.apply_terminal_config(
            &TerminalSettings {
                scrollback_limit_bytes: 0,
                ..TerminalSettings::default()
            }
            .to_vt_config(&ThemeColors::default()),
        );
        backend.feed_bytes(b"doomed-row\r\n")?;
        let before = backend.snapshot_shared()?;
        let selection = AnchoredSelection::from_viewport(
            TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 0 },
                TerminalCellPoint { col: 9, row: 0 },
                TerminalSelectionMode::Character,
            ),
            before.scrollback,
        );
        assert!(!selection.is_evicted(before.scrollback));

        for idx in 0..30 {
            backend.feed_bytes(format!("flood-{idx}\r\n").as_bytes())?;
        }
        let after = backend.snapshot_shared()?;
        assert!(selection.is_evicted(after.scrollback));
        assert_eq!(selection.to_viewport(&after), None);
        assert_eq!(copy_anchored(&mut backend, &after, selection)?, None);
        assert_eq!(
            backend.scrollback_text(selection.anchor, selection.focus)?,
            None
        );

        let single_feed = AnchoredSelection::from_viewport(
            TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 2 },
                TerminalCellPoint { col: 5, row: 2 },
                TerminalSelectionMode::Character,
            ),
            after.scrollback,
        );
        let burst: String = (0..200).map(|idx| format!("burst-{idx}\r\n")).collect();
        backend.feed_bytes(burst.as_bytes())?;
        let after_burst = backend.snapshot_shared()?;
        assert!(single_feed.is_evicted(after_burst.scrollback));
        assert_eq!(
            copy_anchored(&mut backend, &after_burst, single_feed)?,
            None
        );

        let live = AnchoredSelection::from_viewport(
            TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 0 },
                TerminalCellPoint { col: 3, row: 0 },
                TerminalSelectionMode::Character,
            ),
            after.scrollback,
        );
        backend.resize(TerminalSize::new(16, 6, 8, 16)?)?;
        assert!(live.is_evicted(backend.snapshot_shared()?.scrollback));
        Ok(())
    }

    #[test]
    fn ghostty_recent_text_lines_captures_scrollback_viewport_unwrapped_and_alt_screen()
    -> Result<(), CoreError> {
        let size = TerminalSize::new(20, 6, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;
        assert!(backend.recent_text_lines(0)?.is_empty());

        backend.feed_bytes(b"zero-scroll-wrapped-0123456789")?;
        let zero_scroll_lines = backend.recent_text_lines(10)?;
        assert!(
            zero_scroll_lines
                .iter()
                .any(|line| line.contains("zero-scroll-wrapped-0123456789")),
            "primary screen with zero scrollback must still unwrap soft-wrapped lines: {zero_scroll_lines:?}"
        );
        backend.feed_bytes(b"\r\n")?;

        let mut payload = String::new();
        for idx in 0..40 {
            payload.push_str(&format!("history-line-{idx:02}\r\n"));
        }
        payload.push_str("wrapped-prefix-12345wrapped-suffix-67890\r\n");
        payload.push_str("live-viewport-tail");
        backend.feed_bytes(payload.as_bytes())?;

        let recent = backend.recent_text_lines(30)?;
        assert!(
            recent.iter().any(|line| line.contains("history-line-20")),
            "recent_text_lines must include scrollback rows above the 6-row viewport: {recent:?}"
        );
        assert!(
            recent
                .iter()
                .any(|line| line.contains("wrapped-prefix-12345wrapped-suffix-67890")),
            "recent_text_lines must unwrap soft-wrapped lines cleanly: {recent:?}"
        );
        assert!(
            recent
                .iter()
                .any(|line| line.contains("live-viewport-tail")),
            "recent_text_lines must include live viewport text: {recent:?}"
        );

        backend.scroll_viewport(TerminalScroll::Top)?;
        let while_scrolled = backend.recent_text_lines(20)?;
        assert!(
            while_scrolled
                .iter()
                .any(|line| line.contains("history-line-00")),
            "when scrolled up, visible scrolled viewport lines must also be included: {while_scrolled:?}"
        );
        assert!(
            while_scrolled
                .iter()
                .any(|line| line.contains("live-viewport-tail")),
            "when scrolled up, recent active tail must remain searchable: {while_scrolled:?}"
        );

        backend.feed_bytes(b"\x1b[?1049h\x1b[1;1Halt-screen-unique")?;
        let alt_lines = backend.recent_text_lines(20)?;
        assert!(
            alt_lines
                .iter()
                .any(|line| line.contains("alt-screen-unique")),
            "alternate screen text must be captured: {alt_lines:?}"
        );
        assert!(
            !alt_lines
                .iter()
                .any(|line| line.contains("history-line-00")),
            "alternate screen must not leak primary scrollback: {alt_lines:?}"
        );
        Ok(())
    }

    #[test]
    fn ghostty_apply_terminal_config_updates_palette_bold_is_bright_cursor_policy_scheme_and_scrollback()
    -> Result<(), CoreError> {
        use owo_mux_core::{TerminalPalettePreset, TerminalSettings, ThemeColors};

        let size = TerminalSize::new(32, 6, 8, 16)?;
        let mut backend = GhosttyTerminalBackend::new(size)?;

        backend.feed_bytes(b"\x1b[1;31mB\x1b[0m\x1b[31mN\x1b[0m\x1b[1;38;2;12;34;56mR\x1b[0m")?;
        let before = backend.snapshot_shared()?;
        let default_bold_fg = before.cell(0, 0).and_then(|cell| cell.style.fg);
        let default_normal_fg = before.cell(0, 1).and_then(|cell| cell.style.fg);
        let truecolor_before = before.cell(0, 2).and_then(|cell| cell.style.fg);
        assert_eq!(default_bold_fg, default_normal_fg);
        assert_eq!(
            truecolor_before,
            Some(TerminalRgb {
                r: 12,
                g: 34,
                b: 56,
            })
        );
        drop(before);

        let mut settings = TerminalSettings {
            ansi_palette_preset: TerminalPalettePreset::CatppuccinMocha,
            bold_is_bright: true,
            cursor_style: TerminalCursorStyle::Bar,
            cursor_blink: Some(true),
            clipboard_write_policy: TerminalClipboardWritePolicy::Deny,
            scrollback_limit_bytes: 0,
            ..TerminalSettings::default()
        };
        settings.ansi_palette_overrides[1] = Some(0xAA1122);
        settings.ansi_palette_overrides[9] = Some(0xFF5566);
        settings.extended_palette_overrides.insert(200, 0x123456);
        settings.extended_palette_overrides.insert(255, 0xABCDEF);
        let mocha_vt = settings.to_vt_config(&ThemeColors::default());
        backend.apply_terminal_config(&mocha_vt);

        let after = backend.snapshot_shared()?;
        assert_eq!(
            after.palette.default_bg,
            TerminalRgb::from_u32(mocha_vt.default_bg)
        );
        assert_eq!(
            after.palette.default_fg,
            TerminalRgb::from_u32(mocha_vt.default_fg)
        );
        assert_eq!(
            after.palette.cursor,
            mocha_vt.cursor_color.map(TerminalRgb::from_u32)
        );
        assert_eq!(
            after.cell(0, 0).and_then(|cell| cell.style.fg),
            Some(TerminalRgb::from_u32(0xFF5566)),
            "bold_is_bright must promote bold ANSI 1 to bright ANSI 9"
        );
        assert_eq!(
            after.cell(0, 1).and_then(|cell| cell.style.fg),
            Some(TerminalRgb::from_u32(0xAA1122)),
            "normal ANSI 1 must stay unpromoted"
        );
        assert_eq!(
            after.cell(0, 2).and_then(|cell| cell.style.fg),
            Some(TerminalRgb {
                r: 12,
                g: 34,
                b: 56,
            }),
            "bold_is_bright must never corrupt truecolor RGB"
        );
        assert_eq!(
            after.cursor.style,
            TerminalCursorStyle::Bar,
            "set_default_cursor_style must update live cursor visual style immediately"
        );
        assert!(
            after.cursor.blinking,
            "set_default_cursor_blink(Some(true)) must update live cursor blinking immediately"
        );
        drop(after);

        // Verify extended 256-slot palette overrides (16..=255) and live OSC 10/11/12 precedence.
        backend.feed_bytes(b"\r\n\x1b[38;5;200;48;5;255mX\x1b[0m")?;
        backend.feed_bytes(b"\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07")?;
        let osc_snap = backend.snapshot_shared()?;
        let ext_cell = osc_snap
            .cell(1, 0)
            .ok_or_else(|| CoreError::backend("ghostty_test", "missing extended palette cell"))?;
        assert_eq!(ext_cell.style.fg, Some(TerminalRgb::from_u32(0x123456)));
        assert_eq!(ext_cell.style.bg, Some(TerminalRgb::from_u32(0xABCDEF)));
        assert_eq!(osc_snap.palette.default_fg, TerminalRgb::from_u32(0x112233));
        assert_eq!(osc_snap.palette.default_bg, TerminalRgb::from_u32(0x445566));
        assert_eq!(
            osc_snap.palette.cursor,
            Some(TerminalRgb::from_u32(0x778899))
        );
        let render_cfg =
            crate::terminal_canvas::TerminalRenderConfig::from_terminal_settings(&settings, true);
        let painted_palette = crate::terminal_canvas::resolve_terminal_surface_palette_with_config(
            osc_snap.palette,
            ThemeColors::default(),
            &render_cfg,
        );
        assert_eq!(painted_palette.default_fg, TerminalRgb::from_u32(0x112233));
        assert_eq!(painted_palette.default_bg, TerminalRgb::from_u32(0x445566));
        assert_eq!(
            painted_palette.cursor,
            Some(TerminalRgb::from_u32(0x778899))
        );
        drop(osc_snap);

        backend.feed_bytes(b"\x1b[2 q")?;
        let decscusr_block = backend.snapshot_shared()?;
        assert_eq!(decscusr_block.cursor.style, TerminalCursorStyle::Block);
        assert!(!decscusr_block.cursor.blinking);
        drop(decscusr_block);

        backend.feed_bytes(b"\x1b[0 q")?;
        let decscusr_reset = backend.snapshot_shared()?;
        assert_eq!(decscusr_reset.cursor.style, TerminalCursorStyle::Bar);
        assert!(decscusr_reset.cursor.blinking);
        drop(decscusr_reset);

        backend.feed_bytes(b"\x1b[4 q")?;
        let decscusr_underline = backend.snapshot_shared()?;
        assert_eq!(
            decscusr_underline.cursor.style,
            TerminalCursorStyle::Underline
        );
        assert!(!decscusr_underline.cursor.blinking);
        drop(decscusr_underline);

        backend.feed_bytes("\x1b[2J\x1b[H漢\x1b[1;2H".as_bytes())?;
        let wide_tail_snap = backend.snapshot_shared()?;
        assert_eq!(wide_tail_snap.cursor.col, 1);
        assert!(
            wide_tail_snap.cursor.at_wide_tail,
            "cursor positioned on second column of wide glyph must set at_wide_tail"
        );
        drop(wide_tail_snap);

        let _ = backend.drain_events();
        backend.feed_bytes(b"\x1b]52;c;aGVsbG8=\x07")?;
        let denied_events = backend.drain_events();
        assert!(
            !denied_events
                .iter()
                .any(|event| matches!(event, TerminalEvent::ClipboardWrite(_))),
            "ClipboardWritePolicy::Deny must block OSC 52 events: {denied_events:?}"
        );

        let mut light_settings = TerminalSettings {
            ansi_palette_preset: TerminalPalettePreset::SolarizedLight,
            clipboard_write_policy: TerminalClipboardWritePolicy::Allow,
            ..TerminalSettings::default()
        };
        light_settings.scrollback_limit_bytes = 0;
        let light_vt = light_settings.to_vt_config(&ThemeColors::default());
        assert!(light_vt.is_light);
        backend.apply_terminal_config(&light_vt);
        let _ = backend.drain_events();
        backend.feed_bytes(b"\x1b[?996n\x1b]52;c;aGVsbG8=\x07")?;
        let light_events = backend.drain_events();
        assert!(
            light_events.iter().any(
                |event| matches!(event, TerminalEvent::PtyWrite(bytes) if bytes == b"\x1b[?997;2n")
            ),
            "light color scheme must answer CSI ? 996 n with light report: {light_events:?}"
        );
        assert!(
            light_events.iter().any(
                |event| matches!(event, TerminalEvent::ClipboardWrite(text) if text == "hello")
            ),
            "ClipboardWritePolicy::Allow must emit OSC 52 clipboard text: {light_events:?}"
        );

        let dark_vt = TerminalSettings {
            ansi_palette_preset: TerminalPalettePreset::TokyoNight,
            scrollback_limit_bytes: 0,
            ..TerminalSettings::default()
        }
        .to_vt_config(&ThemeColors::default());
        backend.apply_terminal_config(&dark_vt);
        let _ = backend.drain_events();
        backend.feed_bytes(b"\x1b[?996n")?;
        let dark_events = backend.drain_events();
        assert!(
            dark_events.iter().any(
                |event| matches!(event, TerminalEvent::PtyWrite(bytes) if bytes == b"\x1b[?997;1n")
            ),
            "dark color scheme must answer CSI ? 996 n with dark report: {dark_events:?}"
        );

        for idx in 0..30 {
            backend.feed_bytes(format!("line-{idx}\r\n").as_bytes())?;
        }
        let scrollback_rows = backend
            .terminal
            .scrollback_rows()
            .map_err(|err| CoreError::backend("ghostty test scrollback_rows", err.to_string()))?;
        assert_eq!(
            scrollback_rows, 0,
            "scrollback_limit_bytes = 0 must keep zero scrollback rows"
        );

        Ok(())
    }

    #[test]
    fn ghostty_mouse_motion_dedup_persists_across_feed_bytes_and_resets_on_mode_alt_screen_or_resize()
    -> Result<(), CoreError> {
        let mut backend = GhosttyTerminalBackend::new(TerminalSize::new(80, 24, 8, 16)?)?;
        backend.feed_bytes(b"\x1b[?1049h\x1b[?1003h\x1b[?1006h")?;

        let surface = TerminalMouseSurface {
            width_px: 640,
            height_px: 384,
            cell_width_px: 8,
            cell_height_px: 16,
            padding_x_px: 0,
            padding_y_px: 0,
        };
        let motion_at = |col: u16, row: u16| TerminalMouseEvent {
            action: TerminalMouseAction::Motion,
            button: None,
            modifiers: KeyModifiers::default(),
            surface_x_px: f32::from(col) * 8.0 + 4.0,
            surface_y_px: f32::from(row) * 16.0 + 8.0,
            cell: TerminalCellPoint { col, row },
            any_button_pressed: false,
        };

        let first = backend.encode_mouse_event(&motion_at(5, 3), surface)?;
        assert_eq!(first, b"\x1b[<35;6;4M");

        // Ordinary PTY updates (e.g. Claude Code spinner/status redraws) must not defeat same-cell dedup.
        backend.feed_bytes(b"\x1b[1;1HWorking...\r\n")?;
        assert!(
            backend
                .encode_mouse_event(&motion_at(5, 3), surface)?
                .is_empty(),
            "same-cell motion after ordinary feed_bytes must stay deduplicated"
        );

        // Moving to a different cell emits a new motion report.
        assert_eq!(
            backend.encode_mouse_event(&motion_at(6, 3), surface)?,
            b"\x1b[<35;7;4M"
        );

        // Mouse-mode toggle resets dedup so re-enabling reports the cell again.
        backend.feed_bytes(b"\x1b[?1003l")?;
        backend.feed_bytes(b"\x1b[?1003h")?;
        assert_eq!(
            backend.encode_mouse_event(&motion_at(6, 3), surface)?,
            b"\x1b[<35;7;4M"
        );

        // Alternate-screen toggle resets dedup.
        backend.feed_bytes(b"\x1b[?1049l")?;
        assert_eq!(
            backend.encode_mouse_event(&motion_at(6, 3), surface)?,
            b"\x1b[<35;7;4M"
        );

        // Terminal resize resets dedup.
        backend.resize(TerminalSize::new(90, 24, 8, 16)?)?;
        assert_eq!(
            backend.encode_mouse_event(&motion_at(6, 3), surface)?,
            b"\x1b[<35;7;4M"
        );

        Ok(())
    }

    #[test]
    fn ghostty_mouse_mode_gate_skips_ffi_on_normal_pty_and_invalidates_on_split_dec_private_mode()
    -> Result<(), CoreError> {
        let mut backend = GhosttyTerminalBackend::new(TerminalSize::new(80, 24, 8, 16)?)?;
        backend.feed_bytes(b"\x1b[?1003h\x1b[?1006h")?;
        let surface = TerminalMouseSurface {
            width_px: 640,
            height_px: 384,
            cell_width_px: 8,
            cell_height_px: 16,
            padding_x_px: 0,
            padding_y_px: 0,
        };
        let motion = TerminalMouseEvent {
            action: TerminalMouseAction::Motion,
            button: None,
            modifiers: KeyModifiers::default(),
            surface_x_px: 44.0,
            surface_y_px: 56.0,
            cell: TerminalCellPoint { col: 5, row: 3 },
            any_button_pressed: false,
        };

        assert_eq!(backend.encode_mouse_event(&motion, surface)?, b"\x1b[<35;6;4M");
        let queries_after_first = backend.mouse_mode_ffi_queries;
        assert_eq!(queries_after_first, 1, "first motion populates cache once");

        // Normal PTY chunks (plain text, SGR colors, question marks not preceded by CSI) must trigger 0 FFI queries.
        backend.feed_bytes(b"hello world?\r\n")?;
        backend.feed_bytes(b"\x1b[1;32mcolored? output\x1b[0m\r\n")?;
        backend.feed_bytes(b"\x1b[2;1Hcursor move")?;
        assert_eq!(
            backend.mouse_mode_ffi_queries, queries_after_first,
            "normal PTY chunks must perform 0 mouse-mode FFI queries"
        );
        assert!(
            backend.encode_mouse_event(&motion, surface)?.is_empty(),
            "cached mode bits keep same-cell motion deduplicated with 0 FFI queries"
        );
        assert_eq!(backend.mouse_mode_ffi_queries, queries_after_first);

        // DEC private mode split across two feed_bytes chunks (`\x1b[` then `?1003l`) must invalidate cache and reset dedup.
        backend.feed_bytes(b"\x1b[")?;
        assert_eq!(backend.mouse_mode_ffi_queries, queries_after_first);
        backend.feed_bytes(b"?1003l")?;
        assert_eq!(backend.mouse_mode_ffi_queries, queries_after_first + 1);
        backend.feed_bytes(b"\x1b[?1003h")?;
        assert_eq!(
            backend.encode_mouse_event(&motion, surface)?,
            b"\x1b[<35;6;4M",
            "re-enabling mouse tracking after split DEC private mode must emit again"
        );

        Ok(())
    }

    #[test]
    fn ghostty_mode_2026_render_hold_freezes_snapshot_until_release_timeout_resize_or_config()
    -> Result<(), CoreError> {
        use owo_mux_core::{TerminalSettings, ThemeColors};

        let mut backend = GhosttyTerminalBackend::new(TerminalSize::new(32, 4, 8, 16)?)?;
        backend.feed_bytes(b"stable-frame")?;
        let stable = backend.snapshot_shared()?;
        assert_eq!(stable.row_text_trimmed(0), "stable-frame");

        // Begin Mode 2026 synchronized update: partial frame must stay hidden behind `stable`.
        backend.feed_bytes(b"\x1b[?2026h\x1b[1;1H\x1b[2Kpartial-frame")?;
        let held = backend.snapshot_shared()?;
        assert!(
            Arc::ptr_eq(&stable, &held),
            "snapshot_shared must return the last stable backing_snapshot while Mode 2026 is held"
        );
        assert_eq!(held.row_text_trimmed(0), "stable-frame");
        drop(held);
        drop(stable);

        // End Mode 2026: complete frame renders immediately.
        backend.feed_bytes(b"-complete\x1b[?2026l")?;
        let released = backend.snapshot_shared()?;
        assert_eq!(released.row_text_trimmed(0), "partial-frame-complete");
        drop(released);

        // Safety timeout (>1s): clears Mode::SYNC_OUTPUT and renders live screen.
        backend.feed_bytes(b"\x1b[?2026h\x1b[1;1H\x1b[2Kstuck-app-frame")?;
        assert!(
            backend
                .terminal
                .mode(Mode::SYNC_OUTPUT)
                .map_err(|err| CoreError::backend("test sync_output", err.to_string()))?
        );
        backend.render_hold_since = Instant::now().checked_sub(Duration::from_secs(2));
        let timed_out = backend.snapshot_shared()?;
        assert_eq!(timed_out.row_text_trimmed(0), "stuck-app-frame");
        assert!(
            !backend
                .terminal
                .mode(Mode::SYNC_OUTPUT)
                .map_err(|err| CoreError::backend("test sync_output", err.to_string()))?,
            "1s safety timeout must clear Mode::SYNC_OUTPUT in libghostty-vt"
        );
        drop(timed_out);

        // Resize clears active RenderHold so the new dimensions render immediately.
        backend.feed_bytes(b"\x1b[?2026h\x1b[1;1H\x1b[2Kbefore-resize")?;
        backend.resize(TerminalSize::new(40, 6, 8, 16)?)?;
        let after_resize = backend.snapshot_shared()?;
        assert_eq!(after_resize.cols, 40);
        assert_eq!(after_resize.rows, 6);
        assert_eq!(after_resize.row_text_trimmed(0), "before-resize");
        drop(after_resize);

        // apply_terminal_config clears active RenderHold so new config renders immediately.
        backend.feed_bytes(b"\x1b[?2026h\x1b[1;1H\x1b[2Kafter-config")?;
        let vt_cfg = TerminalSettings::default().to_vt_config(&ThemeColors::default());
        backend.apply_terminal_config(&vt_cfg);
        let after_config = backend.snapshot_shared()?;
        assert_eq!(after_config.row_text_trimmed(0), "after-config");

        Ok(())
    }

    #[test]
    fn ghostty_key_paste_focus_encoders_respect_kitty_flags_and_option_as_alt()
    -> Result<(), CoreError> {
        let mut backend = GhosttyTerminalBackend::new(TerminalSize::new(80, 24, 8, 16)?)?;
        assert_eq!(backend.kitty_keyboard_flags()?, 0);
        assert_eq!(backend.encode_focus_event(true)?, None);

        // Enable DECSET 1004 focus reporting + DECSET 2004 bracketed paste.
        backend.feed_bytes(b"\x1b[?1004h\x1b[?2004h")?;
        assert_eq!(backend.encode_focus_event(true)?, Some(b"\x1b[I".to_vec()));
        assert_eq!(backend.encode_focus_event(false)?, Some(b"\x1b[O".to_vec()));

        let bracketed = backend.encode_paste("hello\nworld")?;
        assert_eq!(bracketed, b"\x1b[200~hello\nworld\x1b[201~");
        let sanitized = backend.encode_paste("a\x1b[201~b")?;
        assert!(sanitized.starts_with(b"\x1b[200~"));
        assert!(sanitized.ends_with(b"\x1b[201~"));
        assert!(
            !sanitized[6..sanitized.len() - 6]
                .windows(6)
                .any(|w| w == b"\x1b[201~"),
            "bracketed paste encoder must sanitize embedded end markers"
        );

        // Disable bracketed paste -> newlines become CR.
        backend.feed_bytes(b"\x1b[?2004l")?;
        assert_eq!(backend.encode_paste("ls\npwd")?, b"ls\rpwd");

        // Option-as-Alt must be applied AFTER set_options_from_terminal:
        // Opt+b with option_as_alt=true -> ESC b, with option_as_alt=false -> composed `∫`.
        let opt_b = TerminalKeyEvent::from_input(owo_mux_core::TerminalKeyInput {
            key: "b".into(),
            key_char: Some("∫".into()),
            modifiers: KeyModifiers {
                alt: true,
                ..KeyModifiers::default()
            },
        });
        assert_eq!(backend.encode_key_event(&opt_b, true)?, Some(b"\x1bb".to_vec()));
        assert_eq!(
            backend.encode_key_event(&opt_b, false)?,
            Some("∫".as_bytes().to_vec())
        );

        // Push Kitty Keyboard Protocol flags (DISAMBIGUATE | REPORT_EVENTS = 3).
        backend.feed_bytes(b"\x1b[>3u")?;
        assert_eq!(backend.kitty_keyboard_flags()?, 3);

        let shift_enter = TerminalKeyEvent::from_input(owo_mux_core::TerminalKeyInput {
            key: "enter".into(),
            key_char: None,
            modifiers: KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            },
        });
        assert_eq!(
            backend.encode_key_event(&shift_enter, true)?,
            Some(b"\x1b[13;2u".to_vec())
        );
        // Under DISAMBIGUATE | REPORT_EVENTS (3), Up release is encoded; Enter release requires REPORT_ALL.
        let up_release = TerminalKeyEvent::from_input(owo_mux_core::TerminalKeyInput {
            key: "up".into(),
            key_char: None,
            modifiers: KeyModifiers::default(),
        })
        .with_action(TerminalKeyAction::Release);
        assert_eq!(
            backend.encode_key_event(&up_release, true)?,
            Some(b"\x1b[1;1:3A".to_vec())
        );
        assert_eq!(
            backend.encode_key_event(&shift_enter.clone().with_composing(true), true)?,
            None
        );

        // Push REPORT_ALL | REPORT_EVENTS | DISAMBIGUATE (11) -> Shift+Enter release is encoded.
        backend.feed_bytes(b"\x1b[>11u")?;
        assert_eq!(backend.kitty_keyboard_flags()?, 11);
        assert_eq!(
            backend.encode_key_event(
                &shift_enter.with_action(TerminalKeyAction::Release),
                true,
            )?,
            Some(b"\x1b[13;2:3u".to_vec())
        );

        // Pop both Kitty flag frames back to 0 -> release produces None.
        backend.feed_bytes(b"\x1b[<2u")?;
        assert_eq!(backend.kitty_keyboard_flags()?, 0);
        assert_eq!(backend.encode_key_event(&up_release, true)?, None);

        Ok(())
    }
}
