use crate::error::CoreError;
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

/// Maximum decoded UTF-8 byte length accepted from a write-only OSC 52 clipboard sequence (256 KiB).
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

/// A single cell in a terminal viewport snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCell {
    /// UTF-8 grapheme cluster for this cell. Empty string represents a blank space without heap allocation.
    pub text: String,
    pub style: TerminalCellStyle,
    /// Display column width: `1` for narrow, `2` for wide CJK/emoji lead cell, `0` for spacer continuation.
    pub display_width: u8,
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

    /// Extracts trimmed visible text lines from the current viewport snapshot.
    fn visible_text(&mut self) -> Result<String, CoreError> {
        let snapshot = self.snapshot()?;
        let lines: Vec<String> = snapshot
            .rows_data
            .iter()
            .map(|row| {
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
            })
            .collect();

        let last_non_empty = lines.iter().rposition(|line| !line.is_empty());
        Ok(match last_non_empty {
            Some(end_index) => lines[..=end_index].join("\n"),
            None => String::new(),
        })
    }
}

/// Minimal pure-Rust in-memory `TerminalBackend` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
pub struct SimTerminalBackend {
    size: TerminalSize,
    grid: Vec<TerminalRow>,
    cursor_col: u16,
    cursor_row: u16,
    pending_wrap: bool,
    events: Vec<TerminalEvent>,
    signal_scanner: OscSignalScanner,
    bracketed_paste: bool,
    application_cursor_keys: bool,
    focus_reporting: bool,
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
            pending_wrap: false,
            events: Vec::new(),
            signal_scanner: OscSignalScanner::new(),
            bracketed_paste: false,
            application_cursor_keys: false,
            focus_reporting: false,
        }
    }

    fn blank_row(cols: u16) -> TerminalRow {
        TerminalRow {
            cells: (0..cols).map(|_| TerminalCell::blank()).collect(),
            wrapped: false,
        }
    }

    fn blank_grid(cols: u16, rows: u16) -> Vec<TerminalRow> {
        (0..rows).map(|_| Self::blank_row(cols)).collect()
    }

    fn clear_grid(&mut self) {
        self.grid = Self::blank_grid(self.size.cols(), self.size.rows());
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
    }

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
        }
        // Saturate at u16::MAX before comparing against self.size.cols().
        let next_col = self.cursor_col.saturating_add(1);
        if next_col >= self.size.cols() {
            self.pending_wrap = true;
        } else {
            self.cursor_col = next_col;
        }
    }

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
                "1004" => self.focus_reporting = enabled,
                "2004" => self.bracketed_paste = enabled,
                _ => {}
            }
        }
    }
}

#[cfg(any(test, feature = "sim"))]
impl TerminalBackend for SimTerminalBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        // Emit all Layer 1 state signals (including BEL) via the shared chunk-safe scanner.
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
                        // Parse OSC sequence terminated by BEL (0x07) or ST (ESC \).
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
                        // Parse CSI sequence until final byte in 0x40..=0x7E.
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
        self.size = size;
        self.grid = new_grid;
        self.pending_wrap = false;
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
                visible: true,
            },
            palette: TerminalPalette::default(),
        })
    }

    fn scroll_viewport(&mut self, _scroll: TerminalScroll) -> Result<(), CoreError> {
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
}

#[cfg(any(test, feature = "sim"))]
fn parse_osc52_write_payload(value: &str) -> Option<String> {
    let (target, encoded) = value.split_once(';')?;
    // Only honor standard system clipboard writes (`c` or omitted target); never reply to `?` reads.
    if (!target.is_empty() && !target.contains('c')) || encoded.is_empty() || encoded == "?" {
        return None;
    }
    let decoded = decode_osc52_base64(encoded, MAX_OSC52_CLIPBOARD_BYTES)?;
    if decoded.is_empty() || decoded.len() > MAX_OSC52_CLIPBOARD_BYTES {
        return None;
    }
    String::from_utf8(decoded).ok()
}

#[cfg(any(test, feature = "sim"))]
fn decode_osc52_base64(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    // Upper bound on base64 characters needed to encode `max_bytes` plus padding.
    let max_encoded_chars = max_bytes.div_ceil(3).saturating_mul(4);
    let mut clean: Vec<u8> = Vec::new();
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if clean.len() >= max_encoded_chars {
            return None;
        }
        clean.push(byte);
    }
    if clean.is_empty() || clean.len() % 4 == 1 {
        return None;
    }

    let mut out = Vec::with_capacity((clean.len() / 4).saturating_mul(3) + 2);
    let mut index = 0;
    while index < clean.len() {
        let remaining = clean.len() - index;
        let b0 = decode_osc52_sextet(clean[index])?;
        let b1 = decode_osc52_sextet(*clean.get(index + 1)?)?;
        let c2 = clean.get(index + 2).copied();
        let c3 = clean.get(index + 3).copied();

        let pad2 = matches!(c2, None | Some(b'='));
        let pad3 = matches!(c3, None | Some(b'='));
        if (pad2 || pad3) && remaining > 4 {
            return None;
        }
        if pad2 && !pad3 {
            return None;
        }

        let b2 = if pad2 { 0 } else { decode_osc52_sextet(c2?)? };
        let b3 = if pad3 { 0 } else { decode_osc52_sextet(c3?)? };

        out.push((b0 << 2) | (b1 >> 4));
        if !pad2 {
            out.push((b1 << 4) | (b2 >> 2));
        }
        if !pad3 {
            out.push((b2 << 6) | b3);
        }
        if out.len() > max_bytes {
            return None;
        }
        index += 4;
    }
    Some(out)
}

#[cfg(any(test, feature = "sim"))]
fn decode_osc52_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
