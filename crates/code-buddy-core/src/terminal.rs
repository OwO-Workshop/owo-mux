use crate::domain::SessionTelemetry;
use crate::error::CoreError;
#[cfg(any(test, feature = "sim"))]
use crate::input::{
    TerminalMouseAction, TerminalMouseButton, TerminalMouseFormat, TerminalMouseTrackingMode,
    encode_mouse_event_pure,
};
use crate::input::{TerminalMouseEvent, TerminalMouseSurface};
#[cfg(any(test, feature = "sim"))]
use crate::selection::TerminalCellPoint;
#[cfg(any(test, feature = "sim"))]
use crate::state_detector::OscSignalScanner;

/// Default foreground color for unstyled terminal cells (soft off-white).
pub const DEFAULT_TERMINAL_FG: TerminalRgb = TerminalRgb {
    r: 0xE6,
    g: 0xEB,
    b: 0xF5,
};

/// Default background color for unstyled terminal cells (deep slate).
pub const DEFAULT_TERMINAL_BG: TerminalRgb = TerminalRgb {
    r: 0x10,
    g: 0x13,
    b: 0x1A,
};

/// Default cursor color when the terminal backend does not specify one.
pub const DEFAULT_TERMINAL_CURSOR: TerminalRgb = TerminalRgb {
    r: 0x7A,
    g: 0xB8,
    b: 0xFF,
};

/// Maximum decoded UTF-8 byte length accepted from a write-only OSC 52 clipboard sequence
/// (256 KiB covers realistic tmux/editor selections while bounding untrusted VT memory use).
pub const MAX_OSC52_CLIPBOARD_BYTES: usize = 256 * 1024;

/// Standard 8-column terminal horizontal tab stop interval.
#[cfg(any(test, feature = "sim"))]
const TAB_STOP_COLUMNS: u16 = 8;
/// ASCII Escape byte (`ESC`) used to parse control sequences in `SimTerminalBackend`.
#[cfg(any(test, feature = "sim"))]
const ASCII_ESC: u8 = 0x1B;
/// ASCII Bell byte (`BEL`), which terminates OSC sequences.
#[cfg(any(test, feature = "sim"))]
const ASCII_BEL: u8 = 0x07;

/// 24-bit sRGB color for terminal cell foregrounds, backgrounds, and cursors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl TerminalRgb {
    /// Packs RGB channels into a `0xRRGGBB` integer for UI color helpers.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

/// Validated non-empty terminal viewport geometry in character cells and pixel cell dimensions.
///
/// Fields stay private so zero-row or zero-column sizes cannot be constructed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    cols: u16,
    rows: u16,
    cell_width_px: u32,
    cell_height_px: u32,
}

impl TerminalSize {
    /// Validates and constructs a non-empty terminal grid size.
    pub fn new(
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> Result<Self, CoreError> {
        if cols == 0 || rows == 0 {
            return Err(CoreError::InvalidTerminalSize { cols, rows });
        }
        Ok(Self {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        })
    }

    /// Constructs a `TerminalSize` clamping zero values to 1 so UI layout bounds never fail.
    pub const fn new_clamped(
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> Self {
        Self {
            cols: if cols == 0 { 1 } else { cols },
            rows: if rows == 0 { 1 } else { rows },
            cell_width_px: if cell_width_px == 0 { 1 } else { cell_width_px },
            cell_height_px: if cell_height_px == 0 {
                1
            } else {
                cell_height_px
            },
        }
    }

    /// Returns the number of character columns (always >= 1).
    pub const fn cols(self) -> u16 {
        self.cols
    }

    /// Returns the number of character rows (always >= 1).
    pub const fn rows(self) -> u16 {
        self.rows
    }

    /// Returns the pixel width of one monospace cell.
    pub const fn cell_width_px(self) -> u32 {
        self.cell_width_px
    }

    /// Returns the pixel height of one monospace cell.
    pub const fn cell_height_px(self) -> u32 {
        self.cell_height_px
    }
}

/// Visual styling attributes for a single rendered terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalCellStyle {
    pub fg: Option<TerminalRgb>,
    pub bg: Option<TerminalRgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub invisible: bool,
}

/// Semantic content classification of a terminal cell from OSC 133 shell integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellSemanticContent {
    /// Regular command output or unmarked cell.
    #[default]
    Output,
    /// User-editable command input cell (following OSC 133;B).
    Input,
    /// Non-editable shell prompt cell (between OSC 133;A and OSC 133;B).
    Prompt,
}

/// A single cell in a terminal viewport snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCell {
    /// UTF-8 grapheme cluster for this cell. Empty string represents a blank space without heap allocation.
    pub text: String,
    pub style: TerminalCellStyle,
    /// Display column width: `1` for narrow, `2` for wide CJK/emoji lead cell, `0` for spacer continuation.
    pub display_width: u8,
    /// OSC 133 semantic content classification (`Output`, `Input`, or `Prompt`).
    pub semantic_content: CellSemanticContent,
}

impl TerminalCell {
    /// Creates an empty blank cell with zero heap allocation and default styling.
    pub const fn blank() -> Self {
        Self {
            text: String::new(),
            style: TerminalCellStyle {
                fg: None,
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                inverse: false,
                invisible: false,
            },
            display_width: 1,
            semantic_content: CellSemanticContent::Output,
        }
    }
}

/// One visual row inside a terminal viewport snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRow {
    pub cells: Vec<TerminalCell>,
    /// `true` when this row soft-wraps into the immediately following row without a hard newline.
    pub wrapped: bool,
}

/// Viewport-relative cursor position and visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCursor {
    pub col: u16,
    pub row: u16,
    pub visible: bool,
}

/// Active default palette for a terminal viewport snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalPalette {
    pub default_fg: TerminalRgb,
    pub default_bg: TerminalRgb,
    pub cursor: Option<TerminalRgb>,
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self {
            default_fg: DEFAULT_TERMINAL_FG,
            default_bg: DEFAULT_TERMINAL_BG,
            cursor: Some(DEFAULT_TERMINAL_CURSOR),
        }
    }
}

/// Immutable snapshot of the visible terminal grid ready for GPU rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub rows_data: Vec<TerminalRow>,
    pub cursor: TerminalCursor,
    pub palette: TerminalPalette,
}

/// Viewport scroll command applied to a terminal engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalScroll {
    Delta(isize),
    Top,
    Bottom,
}

/// ConEmu / Ghostty OSC 9;4 progress bar state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalProgressState {
    Remove,
    Set,
    Error,
    Indeterminate,
    Pause,
}

/// Program lifecycle state reported via OSC 7501 (`ESC ] 7501 ; state=... ST`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatusState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

/// Structured status update emitted by an agent over OSC 7501.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatusEvent {
    pub state: ProgramStatusState,
    pub kind: Option<String>,
    pub progress: Option<u8>,
    pub message: Option<String>,
}

/// Semantic shell prompt and command boundary event reported via OSC 133.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIntegrationEvent {
    PromptStart,
    CommandStart,
    CommandExecuted,
    CommandFinished { exit_code: Option<i32> },
}

/// Side-effect event emitted by a terminal engine while parsing VT bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    TitleChanged(String),
    Bell,
    PtyWrite(Vec<u8>),
    WorkingDirectoryChanged(String),
    DesktopNotification {
        title: String,
        body: String,
    },
    ProgressReport {
        state: TerminalProgressState,
        progress: Option<u8>,
    },
    ProgramStatus(ProgramStatusEvent),
    ShellIntegration(ShellIntegrationEvent),
    /// Write-only clipboard payload emitted via OSC 52 (bounded by `MAX_OSC52_CLIPBOARD_BYTES`).
    ClipboardWrite(String),
    /// Live context window usage % and/or active subagent count reported via OSC 7501.
    SessionTelemetry(SessionTelemetry),
}

/// Headless virtual terminal emulation seam (`libghostty-vt 1.0`, `alacritty_terminal`, or sim).
///
/// This trait intentionally does not require `Send` or `Sync` because `libghostty-vt`
/// handles are thread-affine (`!Send + !Sync`) and owned by the UI or terminal thread.
pub trait TerminalBackend {
    /// Feeds raw PTY output bytes into the VT parser and updates terminal state.
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError>;

    /// Resizes the terminal grid and reflows scrollback where supported.
    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError>;

    /// Returns the current terminal dimensions.
    fn size(&self) -> TerminalSize;

    /// Captures a renderable snapshot of the active viewport.
    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError>;

    /// Scrolls the viewport relative to scrollback.
    fn scroll_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError>;

    /// Drains queued terminal events produced since the last call.
    fn drain_events(&mut self) -> Vec<TerminalEvent>;

    /// Returns whether bracketed paste mode (`DECSET 2004`) is active.
    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError>;

    /// Returns whether application cursor keys (`DECCKM`, mode 1) are active.
    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError>;

    /// Returns whether focus event reporting (`DECSET 1004`) is active.
    fn focus_reporting_enabled(&self) -> Result<bool, CoreError>;

    /// Returns whether any DECSET mouse tracking mode (`9`, `1000`, `1002`, `1003`) is active.
    fn mouse_tracking_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    /// Returns whether the alternate screen buffer (`47`, `1047`, `1049`) is currently active.
    fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    /// Returns whether the viewport is pinned to the active area (not scrolled into scrollback).
    fn viewport_is_active(&self) -> Result<bool, CoreError> {
        Ok(true)
    }

    /// Returns whether the cursor is currently in an OSC 133 shell prompt or input area.
    fn cursor_at_prompt(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    /// Returns whether the cursor has a pending soft-wrap at the right margin (next print wraps).
    fn cursor_pending_wrap(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    /// Returns whether alternate-scroll mode (`DECSET 1007`) is active.
    fn alt_scroll_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    /// Encodes a mouse event into VT escape bytes for the terminal's active mouse protocol.
    ///
    /// Returns an empty `Vec` when mouse tracking is disabled or ignores the event.
    fn encode_mouse_event(
        &mut self,
        _event: &TerminalMouseEvent,
        _surface: TerminalMouseSurface,
    ) -> Result<Vec<u8>, CoreError> {
        Ok(Vec::new())
    }

    /// Extracts trimmed visible text lines from the current viewport snapshot.
    fn visible_text(&mut self) -> Result<String, CoreError> {
        let snapshot = self.snapshot()?;
        let lines: Vec<String> = snapshot
            .rows_data
            .iter()
            .map(extract_trimmed_row_text)
            .collect();

        let last_non_empty = lines.iter().rposition(|line| !line.is_empty());
        Ok(match last_non_empty {
            Some(end_index) => lines[..=end_index].join("\n"),
            None => String::new(),
        })
    }

    /// Returns `true` when the viewport is pinned to the live bottom active area (not scrolled up into history).
    fn is_viewport_at_bottom(&self) -> Result<bool, CoreError> {
        Ok(true)
    }

    /// Extracts up to the bottom `max_rows` trimmed visible text lines ending at the last non-empty row, clamping the start row at 0 when fewer lines exist.
    fn tail_visible_lines(&mut self, max_rows: usize) -> Result<Vec<String>, CoreError> {
        if max_rows == 0 {
            return Ok(Vec::new());
        }
        let snapshot = self.snapshot()?;
        let lines: Vec<String> = snapshot
            .rows_data
            .iter()
            .map(extract_trimmed_row_text)
            .collect();
        let Some(last_non_empty) = lines.iter().rposition(|line| !line.is_empty()) else {
            return Ok(Vec::new());
        };
        let end = last_non_empty + 1;
        let start = end.saturating_sub(max_rows);
        Ok(lines[start..end].to_vec())
    }

    /// Returns the native OSC 8 hyperlink URI attached to viewport cell `(col, row)`, or `Ok(None)` when absent.
    fn hyperlink_at(&self, col: u16, row: u16) -> Result<Option<String>, CoreError> {
        let _ = (col, row);
        Ok(None)
    }

    /// Extracts the OSC 133 semantic command output block at viewport `row` (or the latest marked output when `row` is `None`), returning `Ok(None)` when OSC 133 marks are absent.
    fn output_block_at(&self, row: Option<u16>) -> Result<Option<String>, CoreError> {
        let _ = row;
        Ok(None)
    }
}

/// Renders one `TerminalRow` into a right-trimmed plain UTF-8 text line (`RULE-027`).
fn extract_trimmed_row_text(row: &TerminalRow) -> String {
    let mut line = String::new();
    for cell in &row.cells {
        if cell.display_width == 0 {
            continue;
        }
        if cell.text.is_empty() || cell.style.invisible {
            line.push(' ');
        } else {
            line.push_str(&cell.text);
        }
    }
    line.trim_end_matches(' ').to_string()
}

/// Minimal pure-Rust in-memory `TerminalBackend` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
pub struct SimTerminalBackend {
    size: TerminalSize,
    grid: Vec<TerminalRow>,
    cursor_col: u16,
    cursor_row: u16,
    cursor_visible: bool,
    pending_wrap: bool,
    events: Vec<TerminalEvent>,
    signal_scanner: OscSignalScanner,
    bracketed_paste: bool,
    application_cursor_keys: bool,
    focus_reporting: bool,
    mouse_tracking_mode: TerminalMouseTrackingMode,
    mouse_format: TerminalMouseFormat,
    alt_scroll: bool,
    alternate_screen: bool,
    scrollback_offset: usize,
    current_semantic_content: CellSemanticContent,
    last_mouse_motion_report: Option<(
        TerminalCellPoint,
        Option<TerminalMouseButton>,
        bool,
        bool,
        bool,
    )>,
}

#[cfg(any(test, feature = "sim"))]
impl SimTerminalBackend {
    /// Creates an empty in-memory simulated terminal with the given grid dimensions.
    pub fn new(size: TerminalSize) -> Self {
        let grid = Self::blank_grid(size.cols(), size.rows());
        Self {
            size,
            grid,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            pending_wrap: false,
            events: Vec::new(),
            signal_scanner: OscSignalScanner::new(),
            bracketed_paste: false,
            application_cursor_keys: false,
            focus_reporting: false,
            mouse_tracking_mode: TerminalMouseTrackingMode::None,
            mouse_format: TerminalMouseFormat::X10,
            alt_scroll: false,
            alternate_screen: false,
            scrollback_offset: 0,
            current_semantic_content: CellSemanticContent::Output,
            last_mouse_motion_report: None,
        }
    }

    /// Allocates a single blank, non-wrapped `TerminalRow` with `cols` cells.
    fn blank_row(cols: u16) -> TerminalRow {
        TerminalRow {
            cells: (0..cols).map(|_| TerminalCell::blank()).collect(),
            wrapped: false,
        }
    }

    /// Allocates `rows` blank `TerminalRow`s of width `cols`.
    fn blank_grid(cols: u16, rows: u16) -> Vec<TerminalRow> {
        (0..rows).map(|_| Self::blank_row(cols)).collect()
    }

    /// Resets the viewport grid to blank rows and homes the cursor to `(0, 0)`.
    fn clear_grid(&mut self) {
        self.grid = Self::blank_grid(self.size.cols(), self.size.rows());
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
    }

    /// Advances the cursor down one row, scrolling the top row off if already on the last row.
    fn newline(&mut self) {
        // Clamp against 0 so even a 1-row grid stays valid.
        let last_row = self.size.rows().saturating_sub(1);
        if self.cursor_row < last_row {
            self.cursor_row += 1;
        } else if !self.grid.is_empty() {
            self.grid.remove(0);
            self.grid.push(Self::blank_row(self.size.cols()));
        }
    }

    /// Writes `ch` at the cursor, soft-wrapping the current row when `pending_wrap` is armed.
    fn write_char(&mut self, ch: char) {
        if self.pending_wrap {
            if let Some(row) = self.grid.get_mut(usize::from(self.cursor_row)) {
                row.wrapped = true;
            }
            self.cursor_col = 0;
            self.newline();
            self.pending_wrap = false;
        }

        let row_index = usize::from(self.cursor_row);
        let col_index = usize::from(self.cursor_col);
        if let Some(row) = self.grid.get_mut(row_index)
            && let Some(cell) = row.cells.get_mut(col_index)
        {
            cell.text = if ch == ' ' {
                String::new()
            } else {
                ch.to_string()
            };
            cell.semantic_content = self.current_semantic_content;
        }
        // Saturate at u16::MAX before comparing against self.size.cols().
        let next_col = self.cursor_col.saturating_add(1);
        if next_col >= self.size.cols() {
            self.pending_wrap = true;
        } else {
            self.cursor_col = next_col;
        }
    }

    /// Updates tracked DEC private modes (cursor, focus, paste, screen, mouse, alt-scroll) from a CSI parameter slice.
    fn apply_dec_private_modes(&mut self, params: &[u8], enabled: bool) {
        let Some(rest) = params.strip_prefix(b"?") else {
            return;
        };
        let Ok(list) = std::str::from_utf8(rest) else {
            return;
        };
        for mode in list.split(';') {
            match mode {
                "1" => self.application_cursor_keys = enabled,
                "9" => {
                    self.update_mouse_tracking_mode(TerminalMouseTrackingMode::X10, enabled);
                }
                "25" => self.cursor_visible = enabled,
                "47" | "1047" | "1049" => {
                    self.alternate_screen = enabled;
                    if enabled {
                        self.scrollback_offset = 0;
                    }
                }
                "1000" => {
                    self.update_mouse_tracking_mode(TerminalMouseTrackingMode::Normal, enabled);
                }
                "1002" => {
                    self.update_mouse_tracking_mode(
                        TerminalMouseTrackingMode::ButtonEvent,
                        enabled,
                    );
                }
                "1003" => {
                    self.update_mouse_tracking_mode(TerminalMouseTrackingMode::AnyEvent, enabled);
                }
                "1004" => self.focus_reporting = enabled,
                "1006" => {
                    self.mouse_format = if enabled {
                        TerminalMouseFormat::Sgr
                    } else {
                        TerminalMouseFormat::X10
                    };
                }
                "1007" => self.alt_scroll = enabled,
                "2004" => self.bracketed_paste = enabled,
                _ => {}
            }
        }
    }

    /// Transitions the simulated mouse tracking mode and clears motion deduplication state.
    fn update_mouse_tracking_mode(&mut self, mode: TerminalMouseTrackingMode, enabled: bool) {
        if enabled {
            self.mouse_tracking_mode = mode;
        } else if self.mouse_tracking_mode == mode {
            self.mouse_tracking_mode = TerminalMouseTrackingMode::None;
        }
        self.last_mouse_motion_report = None;
    }
}

#[cfg(any(test, feature = "sim"))]
impl TerminalBackend for SimTerminalBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        self.signal_scanner.feed(bytes, &mut self.events);

        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                ASCII_BEL => {
                    index += 1;
                }
                b'\r' => {
                    self.cursor_col = 0;
                    self.pending_wrap = false;
                    index += 1;
                }
                b'\n' => {
                    self.pending_wrap = false;
                    self.newline();
                    index += 1;
                }
                b'\t' => {
                    self.pending_wrap = false;
                    let next_stop = ((self.cursor_col / TAB_STOP_COLUMNS) + 1) * TAB_STOP_COLUMNS;
                    // Clamp tab advancement to the final column of the current row.
                    self.cursor_col = next_stop.min(self.size.cols().saturating_sub(1));
                    index += 1;
                }
                0x08 => {
                    self.pending_wrap = false;
                    // Backspace clamps at column 0.
                    self.cursor_col = self.cursor_col.saturating_sub(1);
                    index += 1;
                }
                ASCII_ESC => {
                    if bytes.get(index + 1) == Some(&b']') {
                        let payload_start = index + 2;
                        let mut cursor = payload_start;
                        let mut end_index = bytes.len();
                        let mut payload_end = bytes.len();
                        let mut terminated = false;
                        while cursor < bytes.len() {
                            if bytes[cursor] == ASCII_BEL {
                                payload_end = cursor;
                                end_index = cursor + 1;
                                terminated = true;
                                break;
                            }
                            if bytes[cursor] == ASCII_ESC && bytes.get(cursor + 1) == Some(&b'\\') {
                                payload_end = cursor;
                                end_index = cursor + 2;
                                terminated = true;
                                break;
                            }
                            cursor += 1;
                        }
                        if terminated
                            && let Ok(osc_body) =
                                std::str::from_utf8(&bytes[payload_start..payload_end])
                            && let Some((code, value)) = osc_body.split_once(';')
                        {
                            match code {
                                "0" | "2" => {
                                    self.events
                                        .push(TerminalEvent::TitleChanged(value.to_string()));
                                }
                                "7" => {
                                    self.events.push(TerminalEvent::WorkingDirectoryChanged(
                                        value.to_string(),
                                    ));
                                }
                                "52" => {
                                    if let Some(clipboard_text) = parse_osc52_write_payload(value) {
                                        self.events
                                            .push(TerminalEvent::ClipboardWrite(clipboard_text));
                                    }
                                }
                                "133" => {
                                    let kind = value.split(';').next().unwrap_or("");
                                    match kind {
                                        "A" => {
                                            self.current_semantic_content =
                                                CellSemanticContent::Prompt;
                                        }
                                        "B" => {
                                            self.current_semantic_content =
                                                CellSemanticContent::Input;
                                        }
                                        "C" | "D" => {
                                            self.current_semantic_content =
                                                CellSemanticContent::Output;
                                        }
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                        index = end_index;
                    } else if bytes.get(index + 1) == Some(&b'P') {
                        // Consume DCS payload (such as tmux passthrough) through ST (ESC \), skipping doubled ESC.
                        let mut cursor = index + 2;
                        let mut end_index = bytes.len();
                        while cursor < bytes.len() {
                            if bytes[cursor] == ASCII_ESC {
                                if bytes.get(cursor + 1) == Some(&b'\\') {
                                    end_index = cursor + 2;
                                    break;
                                }
                                if bytes.get(cursor + 1) == Some(&ASCII_ESC) {
                                    cursor += 2;
                                    continue;
                                }
                            }
                            cursor += 1;
                        }
                        index = end_index;
                    } else if bytes.get(index + 1) == Some(&b'[') {
                        let param_start = index + 2;
                        let mut cursor = param_start;
                        while cursor < bytes.len() && !(0x40..=0x7E).contains(&bytes[cursor]) {
                            cursor += 1;
                        }
                        if cursor < bytes.len() {
                            let final_byte = bytes[cursor];
                            let params = &bytes[param_start..cursor];
                            match final_byte {
                                b'J' if params == b"2" => self.clear_grid(),
                                b'h' => self.apply_dec_private_modes(params, true),
                                b'l' => self.apply_dec_private_modes(params, false),
                                _ => {}
                            }
                            index = cursor + 1;
                        } else {
                            index = bytes.len();
                        }
                    } else {
                        index += 1;
                    }
                }
                byte if byte < 0x80 => {
                    if !byte.is_ascii_control() {
                        self.write_char(char::from(byte));
                    }
                    index += 1;
                }
                _ => {
                    // Decode at most one UTF-8 scalar (up to 4 bytes) to stay O(N) on large streams.
                    let remaining = &bytes[index..];
                    let window = &remaining[..remaining.len().min(4)];
                    match std::str::from_utf8(window) {
                        Ok(valid) => {
                            if let Some(ch) = valid.chars().next() {
                                if !ch.is_control() {
                                    self.write_char(ch);
                                }
                                index += ch.len_utf8();
                            } else {
                                index += 1;
                            }
                        }
                        Err(err) => {
                            if err.valid_up_to() > 0
                                && let Ok(valid) = std::str::from_utf8(&window[..err.valid_up_to()])
                                && let Some(ch) = valid.chars().next()
                            {
                                if !ch.is_control() {
                                    self.write_char(ch);
                                }
                                index += ch.len_utf8();
                            } else {
                                self.write_char('\u{FFFD}');
                                index += err.error_len().unwrap_or(1);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
        let mut new_grid = Self::blank_grid(size.cols(), size.rows());
        let same_width = self.size.cols() == size.cols();
        for (row_idx, new_row) in new_grid.iter_mut().enumerate() {
            if let Some(old_row) = self.grid.get(row_idx) {
                for (col_idx, new_cell) in new_row.cells.iter_mut().enumerate() {
                    if let Some(old_cell) = old_row.cells.get(col_idx) {
                        *new_cell = old_cell.clone();
                    }
                }
                new_row.wrapped = same_width && old_row.wrapped;
            }
        }
        if size.rows() < self.size.rows()
            && let Some(last_row) = new_grid.last_mut()
        {
            // Clear any dangling soft-wrap flag on the truncated bottom row.
            last_row.wrapped = false;
        }
        self.size = size;
        self.grid = new_grid;
        self.pending_wrap = false;
        self.last_mouse_motion_report = None;
        // Clamp cursor into the resized viewport bounds.
        self.cursor_col = self.cursor_col.min(size.cols().saturating_sub(1));
        self.cursor_row = self.cursor_row.min(size.rows().saturating_sub(1));
        Ok(())
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        Ok(TerminalSnapshot {
            cols: self.size.cols(),
            rows: self.size.rows(),
            rows_data: self.grid.clone(),
            cursor: TerminalCursor {
                col: self.cursor_col,
                row: self.cursor_row,
                visible: self.cursor_visible,
            },
            palette: TerminalPalette::default(),
        })
    }

    fn scroll_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        match scroll {
            TerminalScroll::Top => self.scrollback_offset = self.scrollback_offset.max(1),
            TerminalScroll::Bottom => self.scrollback_offset = 0,
            TerminalScroll::Delta(delta) if delta < 0 => {
                self.scrollback_offset =
                    self.scrollback_offset.saturating_add(delta.unsigned_abs());
            }
            TerminalScroll::Delta(delta) if delta > 0 => {
                self.scrollback_offset =
                    self.scrollback_offset.saturating_sub(delta.unsigned_abs());
            }
            TerminalScroll::Delta(_) => {}
        }
        Ok(())
    }

    fn drain_events(&mut self) -> Vec<TerminalEvent> {
        std::mem::take(&mut self.events)
    }

    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.bracketed_paste)
    }

    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.application_cursor_keys)
    }

    fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.focus_reporting)
    }

    fn mouse_tracking_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.mouse_tracking_mode != TerminalMouseTrackingMode::None)
    }

    fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        Ok(self.alternate_screen)
    }

    fn viewport_is_active(&self) -> Result<bool, CoreError> {
        Ok(self.scrollback_offset == 0)
    }

    fn cursor_at_prompt(&self) -> Result<bool, CoreError> {
        Ok(!self.alternate_screen
            && matches!(
                self.current_semantic_content,
                CellSemanticContent::Prompt | CellSemanticContent::Input
            ))
    }

    fn cursor_pending_wrap(&self) -> Result<bool, CoreError> {
        Ok(self.pending_wrap)
    }

    fn alt_scroll_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.alt_scroll)
    }

    fn encode_mouse_event(
        &mut self,
        event: &TerminalMouseEvent,
        _surface: TerminalMouseSurface,
    ) -> Result<Vec<u8>, CoreError> {
        if self.mouse_tracking_mode == TerminalMouseTrackingMode::None {
            self.last_mouse_motion_report = None;
            return Ok(Vec::new());
        }
        let clamped_cell = TerminalCellPoint {
            col: event.cell.col.min(self.size.cols().saturating_sub(1)),
            row: event.cell.row.min(self.size.rows().saturating_sub(1)),
        };
        let mut clamped_event = *event;
        clamped_event.cell = clamped_cell;

        let motion_key = (
            clamped_cell,
            event.button,
            event.modifiers.shift,
            event.modifiers.alt,
            event.modifiers.control,
        );
        if event.action == TerminalMouseAction::Motion {
            if self.last_mouse_motion_report == Some(motion_key) {
                return Ok(Vec::new());
            }
        } else {
            self.last_mouse_motion_report = None;
        }
        let encoded =
            encode_mouse_event_pure(&clamped_event, self.mouse_tracking_mode, self.mouse_format);
        if event.action == TerminalMouseAction::Motion && !encoded.is_empty() {
            self.last_mouse_motion_report = Some(motion_key);
        }
        Ok(encoded)
    }
}

/// Parses a write-only OSC 52 payload (`<target>;<base64>`) into UTF-8 text capped at `MAX_OSC52_CLIPBOARD_BYTES`.
#[cfg(any(test, feature = "sim"))]
fn parse_osc52_write_payload(value: &str) -> Option<String> {
    let (target, encoded) = value.split_once(';')?;
    // Only honor standard system clipboard writes (`c` or omitted target); never reply to `?` reads.
    if (!target.is_empty() && !target.contains('c')) || encoded.is_empty() || encoded == "?" {
        return None;
    }
    let decoded =
        crate::json::decode_base64_bounded(encoded, MAX_OSC52_CLIPBOARD_BYTES, false).ok()?;
    if decoded.is_empty() || decoded.len() > MAX_OSC52_CLIPBOARD_BYTES {
        return None;
    }
    String::from_utf8(decoded).ok()
}
