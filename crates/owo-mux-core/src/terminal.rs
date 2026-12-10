#[cfg(any(test, feature = "sim"))]
use std::collections::VecDeque;
use std::sync::Arc;

use crate::domain::SessionTelemetry;
use crate::error::CoreError;
#[cfg(any(test, feature = "sim"))]
use crate::input::{
    KITTY_FLAGS_MASK, TerminalMouseAction, TerminalMouseButton, TerminalMouseFormat,
    TerminalMouseTrackingMode, encode_mouse_event_pure,
};
use crate::input::{
    TerminalKeyEvent, TerminalMouseEvent, TerminalMouseSurface, encode_key_event_with_options,
    encode_paste_bytes,
};
#[cfg(any(test, feature = "sim"))]
use crate::selection::TerminalCellPoint;
#[cfg(any(test, feature = "sim"))]
use crate::state_detector::OscSignalScanner;
use crate::state_detector::{FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE};
use crate::terminal_settings::{TerminalCursorStyle, TerminalVtConfig};

/// High-bit sentinel tag distinguishing a `TerminalSnapshot::graphemes` table index from an inline Unicode scalar (`<= 0x10FFFF`).
const GRAPHEME_INDEX_TAG: u32 = 0x8000_0000;
/// Maximum index representable inside the 31-bit grapheme-table offset space of `CellGlyph`.
const MAX_GRAPHEME_TABLE_INDEX: usize = (GRAPHEME_INDEX_TAG - 1) as usize;

/// Default foreground color for unstyled terminal cells (`Warm Ink` `#ECEAE4` from `tokens.json`).
pub const DEFAULT_TERMINAL_FG: TerminalRgb = TerminalRgb {
    r: 0xEC,
    g: 0xEA,
    b: 0xE4,
};

/// Default background color for unstyled terminal cells (`Anodized Black` `#101113` from `tokens.json`).
pub const DEFAULT_TERMINAL_BG: TerminalRgb = TerminalRgb {
    r: 0x10,
    g: 0x11,
    b: 0x13,
};

/// Default cursor color when the terminal backend does not specify one (`Starlight Blue` `#8DB4FF` from `tokens.json`).
pub const DEFAULT_TERMINAL_CURSOR: TerminalRgb = TerminalRgb {
    r: 0x8D,
    g: 0xB4,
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
/// Maximum scrollback rows retained by `SimTerminalBackend` for `recent_text_lines` parity tests (`PROG-051`).
#[cfg(any(test, feature = "sim"))]
const SIM_MAX_SCROLLBACK_LINES: usize = 256;

/// 24-bit sRGB color for terminal cell foregrounds, backgrounds, and cursors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl TerminalRgb {
    /// Unpacks a 24-bit `0xRRGGBB` integer into a `TerminalRgb`.
    pub const fn from_u32(rgb: u32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as u8,
            g: ((rgb >> 8) & 0xFF) as u8,
            b: (rgb & 0xFF) as u8,
        }
    }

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct TerminalCellStyle {
    pub fg: Option<TerminalRgb>,
    pub bg: Option<TerminalRgb>,
    pub bold: bool,
    /// SGR 2 faint/dim: the renderer draws the foreground at reduced opacity.
    pub faint: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub invisible: bool,
}

impl TerminalCellStyle {
    /// Returns `true` when this cell paints an explicit or inverse background quad.
    pub const fn has_bg_or_inverse(self) -> bool {
        self.bg.is_some() || self.inverse
    }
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

/// Compact 4-byte `Copy` representation of a terminal cell's grapheme cluster.
///
/// Encodes blank/space cells as `0`, single Unicode scalars inline (`1..=0x10FFFF`), and
/// rare multi-scalar grapheme clusters as a tagged index into `TerminalSnapshot::graphemes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct CellGlyph(u32);

impl CellGlyph {
    /// Blank or space cell with zero heap storage.
    pub const EMPTY: Self = Self(0);

    /// Encodes a single Unicode scalar inline, folding `'\0'` and `' '` into `CellGlyph::EMPTY`.
    pub const fn from_char(ch: char) -> Self {
        if ch == '\0' || ch == ' ' {
            Self::EMPTY
        } else {
            Self(ch as u32)
        }
    }

    /// Encodes an index into `TerminalSnapshot::graphemes`, returning `None` if it exceeds the 31-bit index cap.
    pub fn from_grapheme_index(index: usize) -> Option<Self> {
        if index > MAX_GRAPHEME_TABLE_INDEX {
            return None;
        }
        u32::try_from(index)
            .ok()
            .map(|idx| Self(GRAPHEME_INDEX_TAG | idx))
    }

    /// Returns `true` when this glyph is empty/blank.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when this glyph indexes a multi-scalar cluster in `TerminalSnapshot::graphemes`.
    pub const fn is_grapheme_cluster(self) -> bool {
        (self.0 & GRAPHEME_INDEX_TAG) != 0
    }

    /// Returns the inline Unicode scalar if this cell stores a single non-empty character.
    pub const fn inline_char(self) -> Option<char> {
        if self.0 == 0 || self.is_grapheme_cluster() {
            None
        } else {
            char::from_u32(self.0)
        }
    }

    /// Returns the overflow table index if this cell references `TerminalSnapshot::graphemes`.
    pub const fn grapheme_index(self) -> Option<usize> {
        if self.is_grapheme_cluster() {
            Some((self.0 & !GRAPHEME_INDEX_TAG) as usize)
        } else {
            None
        }
    }
}

/// A single `Copy` cell in a flat terminal viewport snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCell {
    /// Compact inline scalar or grapheme-table reference; `CellGlyph::EMPTY` represents a blank space.
    pub glyph: CellGlyph,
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
            glyph: CellGlyph::EMPTY,
            style: TerminalCellStyle {
                fg: None,
                bg: None,
                bold: false,
                faint: false,
                italic: false,
                underline: false,
                inverse: false,
                invisible: false,
            },
            display_width: 1,
            semantic_content: CellSemanticContent::Output,
        }
    }

    /// Creates a styled cell from a single Unicode scalar and display column width.
    pub const fn from_char(ch: char, style: TerminalCellStyle, display_width: u8) -> Self {
        Self {
            glyph: CellGlyph::from_char(ch),
            style,
            display_width,
            semantic_content: CellSemanticContent::Output,
        }
    }
}

/// Sentinel `TerminalRowMeta::row_id` when a backend does not assign a stable row identity (`RULE-027`).
pub const ABSENT_ROW_ID: [u64; 2] = [0, 0];

/// Per-row metadata stored alongside the flat contiguous cell grid in `TerminalSnapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalRowMeta {
    /// Opaque stable row identity from `libghostty-vt` (`RowId::0`) that tracks rows across scrolls; `ABSENT_ROW_ID` if absent.
    pub row_id: [u64; 2],
    /// Monotonic revision bumped when this row's visible cell contents change.
    pub row_generation: u64,
    /// `true` when this row soft-wraps into the immediately following row without a hard newline.
    pub wrapped: bool,
    /// `true` when any cell in this row has an explicit `bg` color or `inverse` attribute.
    pub has_bg_or_inverse: bool,
    /// `true` when any cell in this row references `TerminalSnapshot::graphemes`.
    pub has_graphemes: bool,
}

/// Viewport-relative cursor position, visibility, visual style, blink state, and wide-cell hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCursor {
    pub col: u16,
    pub row: u16,
    pub visible: bool,
    pub style: TerminalCursorStyle,
    pub blinking: bool,
    pub at_wide_tail: bool,
}

impl Default for TerminalCursor {
    fn default() -> Self {
        Self {
            col: 0,
            row: 0,
            visible: false,
            style: TerminalCursorStyle::Block,
            blinking: false,
            at_wide_tail: false,
        }
    }
}

impl TerminalCursor {
    /// Constructs a `Block` cursor at `(col, row)` with the given visibility and default flags.
    pub const fn new(col: u16, row: u16, visible: bool) -> Self {
        Self {
            col,
            row,
            visible,
            style: TerminalCursorStyle::Block,
            blinking: false,
            at_wide_tail: false,
        }
    }

    /// Constructs a hidden cursor at `(0, 0)`.
    pub const fn hidden() -> Self {
        Self::new(0, 0, false)
    }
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

/// Immutable flat snapshot of the visible terminal grid ready for zero-copy `Arc` GPU rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    /// Row-major contiguous grid of `usize::from(rows) * usize::from(cols)` cells.
    pub cells: Vec<TerminalCell>,
    /// Per-row metadata slice of length `usize::from(rows)`.
    pub row_meta: Vec<TerminalRowMeta>,
    /// Overflow table for rare multi-scalar grapheme clusters (remains empty with 0 heap allocs on normal grids).
    pub graphemes: Vec<String>,
    pub cursor: TerminalCursor,
    pub palette: TerminalPalette,
    /// Absolute scrollback position of this viewport; all zero for backends without scrollback.
    pub scrollback: TerminalScrollback,
}

impl TerminalSnapshot {
    /// Allocates a blank `cols x rows` flat terminal snapshot with default palette and hidden cursor at `(0, 0)`.
    ///
    /// Clamps `cols * rows` with `saturating_mul` so `u16` grid construction stays infallible on narrow platforms.
    pub fn blank(cols: u16, rows: u16) -> Self {
        let cell_count = usize::from(cols).saturating_mul(usize::from(rows));
        Self {
            cols,
            rows,
            cells: vec![TerminalCell::blank(); cell_count],
            row_meta: vec![TerminalRowMeta::default(); usize::from(rows)],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: TerminalScrollback::default(),
        }
    }

    /// Returns the number of rows present in this snapshot.
    pub fn row_count(&self) -> usize {
        self.row_meta.len()
    }

    /// Returns the contiguous slice of cells belonging to `row_index`, or `None` if out of bounds.
    pub fn row_cells(&self, row_index: usize) -> Option<&[TerminalCell]> {
        if row_index >= self.row_meta.len() {
            return None;
        }
        let cols = usize::from(self.cols);
        let start = row_index.checked_mul(cols)?;
        let end = start.checked_add(cols)?;
        self.cells.get(start..end)
    }

    /// Returns the mutable contiguous slice of cells belonging to `row_index`, or `None` if out of bounds.
    pub fn row_cells_mut(&mut self, row_index: usize) -> Option<&mut [TerminalCell]> {
        if row_index >= self.row_meta.len() {
            return None;
        }
        let cols = usize::from(self.cols);
        let start = row_index.checked_mul(cols)?;
        let end = start.checked_add(cols)?;
        self.cells.get_mut(start..end)
    }

    /// Returns the per-row metadata for `row_index`, or `None` if out of bounds.
    pub fn row_meta(&self, row_index: usize) -> Option<&TerminalRowMeta> {
        self.row_meta.get(row_index)
    }

    /// Returns the cell at `(row_index, col_index)`, or `None` if out of bounds.
    pub fn cell(&self, row_index: usize, col_index: usize) -> Option<&TerminalCell> {
        self.row_cells(row_index)?.get(col_index)
    }

    /// Resolves a multi-scalar grapheme cluster from the overflow table for `cell`, if any.
    pub fn cell_grapheme(&self, cell: &TerminalCell) -> Option<&str> {
        cell.glyph
            .grapheme_index()
            .and_then(|idx| self.graphemes.get(idx).map(String::as_str))
    }

    /// Returns a zero-alloc `&str` view of `cell`'s visible glyph using caller stack storage `inline_buf`.
    ///
    /// Returns `""` for blank cells (ignoring `invisible` so callers decide whether to substitute `' '`).
    pub fn cell_text<'a>(&'a self, cell: &TerminalCell, inline_buf: &'a mut [u8; 4]) -> &'a str {
        if let Some(ch) = cell.glyph.inline_char() {
            ch.encode_utf8(inline_buf)
        } else {
            self.cell_grapheme(cell).unwrap_or_default()
        }
    }

    /// Appends `cell`'s rendered text to `out`, substituting `' '` for empty or concealed (`invisible`) cells.
    pub fn push_cell_text(&self, cell: &TerminalCell, out: &mut String) {
        if cell.style.invisible || cell.glyph.is_empty() {
            out.push(' ');
        } else if let Some(ch) = cell.glyph.inline_char() {
            out.push(ch);
        } else if let Some(cluster) = self.cell_grapheme(cell) {
            out.push_str(cluster);
        } else {
            out.push(' ');
        }
    }

    /// Encodes `text` as an inline `CellGlyph` when it has 0–1 scalars, or interns it into `self.graphemes`.
    pub fn intern_grapheme(&mut self, text: &str) -> CellGlyph {
        if text.is_empty() || text == " " {
            return CellGlyph::EMPTY;
        }
        let mut chars = text.chars();
        let Some(first) = chars.next() else {
            return CellGlyph::EMPTY;
        };
        if chars.next().is_none() {
            return CellGlyph::from_char(first);
        }
        let index = self.graphemes.len();
        match CellGlyph::from_grapheme_index(index) {
            Some(glyph) => {
                self.graphemes.push(text.to_string());
                glyph
            }
            None => CellGlyph::from_char(first),
        }
    }

    /// Re-packs `self.graphemes` so overwritten multi-scalar rows never leak unbounded side-table entries.
    ///
    /// Invariant: every row containing a `CellGlyph::is_grapheme_cluster()` cell must have
    /// `row_meta[row_index].has_graphemes == true` before calling this method. Cells referencing
    /// out-of-bounds or overflowing indices are cleared to `CellGlyph::EMPTY`.
    pub fn compact_graphemes(&mut self) {
        if self.graphemes.is_empty() {
            return;
        }
        let cols = usize::from(self.cols);
        let mut new_graphemes: Vec<String> = Vec::new();
        for row_index in 0..self.row_meta.len() {
            if !self.row_meta[row_index].has_graphemes {
                continue;
            }
            let Some(start) = row_index.checked_mul(cols) else {
                continue;
            };
            let Some(end) = start.checked_add(cols) else {
                continue;
            };
            let Some(row_cells) = self.cells.get_mut(start..end) else {
                continue;
            };
            let mut row_still_has_graphemes = false;
            for cell in row_cells {
                if let Some(old_idx) = cell.glyph.grapheme_index() {
                    if let Some(existing) = self.graphemes.get(old_idx) {
                        let new_idx = new_graphemes.len();
                        if let Some(reindexed) = CellGlyph::from_grapheme_index(new_idx) {
                            new_graphemes.push(existing.clone());
                            cell.glyph = reindexed;
                            row_still_has_graphemes = true;
                        } else {
                            cell.glyph = CellGlyph::EMPTY;
                        }
                    } else {
                        cell.glyph = CellGlyph::EMPTY;
                    }
                }
            }
            self.row_meta[row_index].has_graphemes = row_still_has_graphemes;
        }
        self.graphemes = new_graphemes;
    }

    /// Renders `row_index` into a right-trimmed plain UTF-8 text line (`RULE-027`).
    pub fn row_text_trimmed(&self, row_index: usize) -> String {
        let Some(cells) = self.row_cells(row_index) else {
            return String::new();
        };
        let mut line = String::new();
        for cell in cells {
            if cell.display_width == 0 {
                continue;
            }
            self.push_cell_text(cell, &mut line);
        }
        line.trim_end_matches(' ').to_string()
    }

    /// Renders all rows in this snapshot into logical lines by joining contiguous soft-wrapped rows (`RULE-027`).
    pub fn logical_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.row_count());
        let mut row_idx = 0usize;
        while row_idx < self.row_count() {
            let mut line = self.row_text_trimmed(row_idx);
            while self.row_meta(row_idx).is_some_and(|meta| meta.wrapped)
                && row_idx + 1 < self.row_count()
            {
                row_idx += 1;
                line.push_str(&self.row_text_trimmed(row_idx));
            }
            lines.push(line);
            row_idx += 1;
        }
        lines
    }
}

/// Absolute scrollback row numbers for a viewport, modelled on Ghostty's tracked selection pins.
///
/// Rows count from the first row the terminal ever kept, so a row keeps its number through
/// viewport scrolling and new output; rows below `first_row` were evicted from scrollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalScrollback {
    /// Absolute row of the oldest row still held in scrollback.
    pub first_row: u64,
    /// Absolute row drawn at viewport row 0.
    pub viewport_top: u64,
}

/// Cell named by its absolute scrollback row (see `TerminalScrollback`) and column.
///
/// Field order gives the derived `Ord` reading order: row first, then column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TerminalScrollbackPoint {
    pub row: u64,
    pub col: u16,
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
    /// Native OSC 8 hyperlink URI (`http(s)://` or `file://`, capped at `MAX_OSC8_HYPERLINK_BYTES`).
    HyperlinkDiscovered(String),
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

    /// Captures an immutable shared snapshot of the active viewport, avoiding deep clones on reuse.
    fn snapshot_shared(&mut self) -> Result<Arc<TerminalSnapshot>, CoreError> {
        self.snapshot().map(Arc::new)
    }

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

    /// Returns the active Kitty Keyboard Protocol progressive-enhancement flags bitmask (`0` when inactive).
    fn kitty_keyboard_flags(&self) -> Result<u8, CoreError> {
        Ok(0)
    }

    /// Encodes a keyboard event into VT escape bytes for this terminal's active keyboard modes
    /// (`DECCKM`, Kitty Keyboard Protocol), or `Ok(None)` when the event produces no PTY bytes.
    fn encode_key_event(
        &mut self,
        event: &TerminalKeyEvent,
        option_as_alt: bool,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        let app_cursor = self.application_cursor_keys_enabled()?;
        let kitty_flags = self.kitty_keyboard_flags()?;
        Ok(encode_key_event_with_options(
            event,
            app_cursor,
            option_as_alt,
            kitty_flags,
        ))
    }

    /// Encodes clipboard text for pasting into this terminal, honoring `DECSET 2004` bracketed paste.
    fn encode_paste(&self, text: &str) -> Result<Vec<u8>, CoreError> {
        let bracketed = self.bracketed_paste_enabled()?;
        Ok(encode_paste_bytes(text, bracketed))
    }

    /// Encodes a terminal focus transition when `DECSET 1004` focus reporting is enabled, or `Ok(None)` when disabled.
    fn encode_focus_event(&self, focused: bool) -> Result<Option<Vec<u8>>, CoreError> {
        if !self.focus_reporting_enabled()? {
            return Ok(None);
        }
        let seq = if focused {
            FOCUS_IN_SEQUENCE
        } else {
            FOCUS_OUT_SEQUENCE
        };
        Ok(Some(seq.to_vec()))
    }

    /// Extracts trimmed visible text lines from the current viewport snapshot.
    fn visible_text(&mut self) -> Result<String, CoreError> {
        let snapshot = self.snapshot_shared()?;
        let lines: Vec<String> = (0..snapshot.row_count())
            .map(|row_idx| snapshot.row_text_trimmed(row_idx))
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
        let snapshot = self.snapshot_shared()?;
        let lines: Vec<String> = (0..snapshot.row_count())
            .map(|row_idx| snapshot.row_text_trimmed(row_idx))
            .collect();
        let Some(last_non_empty) = lines.iter().rposition(|line| !line.is_empty()) else {
            return Ok(Vec::new());
        };
        let end = last_non_empty + 1;
        let start = end.saturating_sub(max_rows);
        Ok(lines[start..end].to_vec())
    }

    /// Extracts up to `max_lines` recent plain-text lines spanning scrollback and viewport, ordered oldest-to-newest.
    ///
    /// Backends without scrollback history fall back to `tail_visible_lines`.
    fn recent_text_lines(&mut self, max_lines: usize) -> Result<Vec<String>, CoreError> {
        self.tail_visible_lines(max_lines)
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

    /// Applies live VT-level terminal configuration (palette, default colors, cursor style/blink, scrollback, clipboard policy).
    fn apply_terminal_config(&mut self, _config: &TerminalVtConfig) {}

    /// Formats plain text from `start` to `end` (inclusive, absolute scrollback rows), joining soft wraps and trimming line ends.
    ///
    /// Returns `Ok(None)` when the backend keeps no scrollback or either end was evicted.
    fn scrollback_text(
        &mut self,
        start: TerminalScrollbackPoint,
        end: TerminalScrollbackPoint,
    ) -> Result<Option<String>, CoreError> {
        let _ = (start, end);
        Ok(None)
    }
}

/// Minimal pure-Rust in-memory `TerminalBackend` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
pub struct SimTerminalBackend {
    size: TerminalSize,
    cells: Vec<TerminalCell>,
    row_meta: Vec<TerminalRowMeta>,
    scrollback_lines: VecDeque<String>,
    next_row_id: u64,
    next_row_generation: u64,
    cursor_col: u16,
    cursor_row: u16,
    cursor_visible: bool,
    pending_wrap: bool,
    events: Vec<TerminalEvent>,
    signal_scanner: OscSignalScanner,
    bracketed_paste: bool,
    application_cursor_keys: bool,
    focus_reporting: bool,
    kitty_keyboard_stack: Vec<u8>,
    mouse_tracking_mode: TerminalMouseTrackingMode,
    mouse_format: TerminalMouseFormat,
    alt_scroll: bool,
    alternate_screen: bool,
    scrollback_offset: usize,
    current_semantic_content: CellSemanticContent,
    current_style: TerminalCellStyle,
    last_mouse_motion_report: Option<(
        TerminalCellPoint,
        Option<TerminalMouseButton>,
        bool,
        bool,
        bool,
    )>,
    applied_config: Option<TerminalVtConfig>,
    osc_fg_override: Option<TerminalRgb>,
    osc_bg_override: Option<TerminalRgb>,
    osc_cursor_override: Option<TerminalRgb>,
}

#[cfg(any(test, feature = "sim"))]
impl SimTerminalBackend {
    /// Creates an empty in-memory simulated terminal with the given grid dimensions.
    pub fn new(size: TerminalSize) -> Self {
        let mut next_row_id = 1u64;
        let (cells, row_meta) = Self::blank_grid(size.cols(), size.rows(), &mut next_row_id);
        Self {
            size,
            cells,
            row_meta,
            scrollback_lines: VecDeque::new(),
            next_row_id,
            next_row_generation: 2,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            pending_wrap: false,
            events: Vec::new(),
            signal_scanner: OscSignalScanner::new(),
            bracketed_paste: false,
            application_cursor_keys: false,
            focus_reporting: false,
            kitty_keyboard_stack: Vec::new(),
            mouse_tracking_mode: TerminalMouseTrackingMode::None,
            mouse_format: TerminalMouseFormat::X10,
            alt_scroll: false,
            alternate_screen: false,
            scrollback_offset: 0,
            current_semantic_content: CellSemanticContent::Output,
            current_style: TerminalCellStyle::default(),
            last_mouse_motion_report: None,
            applied_config: None,
            osc_fg_override: None,
            osc_bg_override: None,
            osc_cursor_override: None,
        }
    }

    /// Returns the most recent `TerminalVtConfig` applied to this simulated terminal backend, if any.
    pub fn applied_terminal_config(&self) -> Option<&TerminalVtConfig> {
        self.applied_config.as_ref()
    }

    /// Allocates a fresh `TerminalRowMeta` with a unique synthetic `row_id`.
    fn fresh_row_meta(next_row_id: &mut u64) -> TerminalRowMeta {
        let id = *next_row_id;
        *next_row_id = next_row_id.wrapping_add(1).max(1);
        TerminalRowMeta {
            row_id: [1, id],
            row_generation: 1,
            wrapped: false,
            has_bg_or_inverse: false,
            has_graphemes: false,
        }
    }

    /// Allocates flat blank `cells` and per-row metadata for a `cols x rows` viewport, clamping `cols * rows` on overflow.
    fn blank_grid(
        cols: u16,
        rows: u16,
        next_row_id: &mut u64,
    ) -> (Vec<TerminalCell>, Vec<TerminalRowMeta>) {
        let cell_count = usize::from(cols).saturating_mul(usize::from(rows));
        let cells = vec![TerminalCell::blank(); cell_count];
        let row_meta = (0..rows)
            .map(|_| Self::fresh_row_meta(next_row_id))
            .collect();
        (cells, row_meta)
    }

    /// Bumps and returns the next monotonic row generation counter.
    fn bump_generation(&mut self) -> u64 {
        let generation = self.next_row_generation;
        self.next_row_generation = self.next_row_generation.wrapping_add(1).max(1);
        generation
    }

    /// Resets the viewport grid to blank rows and homes the cursor to `(0, 0)`.
    fn clear_grid(&mut self) {
        let (cells, row_meta) =
            Self::blank_grid(self.size.cols(), self.size.rows(), &mut self.next_row_id);
        self.cells = cells;
        self.row_meta = row_meta;
        self.cursor_col = 0;
        self.cursor_row = 0;
        self.pending_wrap = false;
    }

    /// Advances the cursor down one row, scrolling the top row off if already on the last row.
    ///
    /// Clamps row and tail-slice arithmetic at `0` so even a 1-row grid scrolls safely without underflow.
    fn newline(&mut self) {
        let last_row = self.size.rows().saturating_sub(1);
        if self.cursor_row < last_row {
            self.cursor_row += 1;
        } else if !self.row_meta.is_empty() {
            let cols = usize::from(self.size.cols());
            if !self.alternate_screen
                && let Some(top_row) = self.cells.get(..cols)
            {
                let mut scrolled_line = String::with_capacity(cols);
                for cell in top_row {
                    if cell.display_width == 0 {
                        continue;
                    }
                    if cell.style.invisible || cell.glyph.is_empty() {
                        scrolled_line.push(' ');
                    } else if let Some(ch) = cell.glyph.inline_char() {
                        scrolled_line.push(ch);
                    } else {
                        scrolled_line.push(' ');
                    }
                }
                let trimmed = scrolled_line.trim_end_matches(' ').to_string();
                if self.scrollback_lines.len() >= SIM_MAX_SCROLLBACK_LINES {
                    let _ = self.scrollback_lines.pop_front();
                }
                self.scrollback_lines.push_back(trimmed);
            }
            let total = self.cells.len();
            if cols < total {
                self.cells.copy_within(cols..total, 0);
            }
            if let Some(tail) = self.cells.get_mut(total.saturating_sub(cols)..total) {
                tail.fill(TerminalCell::blank());
            }
            self.row_meta.remove(0);
            self.row_meta
                .push(Self::fresh_row_meta(&mut self.next_row_id));
        }
    }

    /// Writes `ch` at the cursor, soft-wrapping the current row when `pending_wrap` is armed.
    fn write_char(&mut self, ch: char) {
        if self.pending_wrap {
            if let Some(meta) = self.row_meta.get_mut(usize::from(self.cursor_row)) {
                meta.wrapped = true;
            }
            self.cursor_col = 0;
            self.newline();
            self.pending_wrap = false;
        }

        let row_index = usize::from(self.cursor_row);
        let col_index = usize::from(self.cursor_col);
        let cols = usize::from(self.size.cols());
        if let Some(cell_idx) = row_index
            .checked_mul(cols)
            .and_then(|start| start.checked_add(col_index))
            && let Some(cell) = self.cells.get_mut(cell_idx)
        {
            cell.glyph = CellGlyph::from_char(ch);
            cell.style = self.current_style;
            cell.semantic_content = self.current_semantic_content;
            let next_gen = self.bump_generation();
            if let Some(meta) = self.row_meta.get_mut(row_index) {
                meta.row_generation = next_gen;
                if self.current_style.has_bg_or_inverse() {
                    meta.has_bg_or_inverse = true;
                }
            }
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

    /// Applies Kitty Keyboard Protocol push (`>flags u`) and pop (`<n u`) sequences.
    fn apply_kitty_keyboard_mode(&mut self, params: &[u8]) {
        const MAX_KITTY_STACK_DEPTH: usize = 8;
        if let Some(rest) = params.strip_prefix(b">") {
            let flags = (std::str::from_utf8(rest)
                .ok()
                .and_then(|raw| raw.parse::<u32>().ok())
                .unwrap_or(0) as u8)
                & KITTY_FLAGS_MASK;
            if self.kitty_keyboard_stack.len() >= MAX_KITTY_STACK_DEPTH {
                self.kitty_keyboard_stack.remove(0);
            }
            self.kitty_keyboard_stack.push(flags);
        } else if let Some(rest) = params.strip_prefix(b"<") {
            let count = std::str::from_utf8(rest)
                .ok()
                .and_then(|raw| raw.parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(1);
            let new_len = self.kitty_keyboard_stack.len().saturating_sub(count);
            self.kitty_keyboard_stack.truncate(new_len);
        }
    }

    /// Updates `current_style` from a CSI SGR (`m`) parameter slice (reset, inverse, and background color).
    fn apply_sgr(&mut self, params: &[u8]) {
        let Ok(list) = std::str::from_utf8(params) else {
            return;
        };
        if list.is_empty() {
            self.current_style = TerminalCellStyle::default();
            return;
        }
        let codes: Vec<Option<u16>> = list
            .split(';')
            .map(|part| {
                if part.is_empty() {
                    Some(0)
                } else {
                    part.parse::<u16>().ok()
                }
            })
            .collect();
        let mut idx = 0usize;
        while let Some(&code) = codes.get(idx) {
            match code {
                Some(0) => self.current_style = TerminalCellStyle::default(),
                Some(7) => self.current_style.inverse = true,
                Some(27) => self.current_style.inverse = false,
                Some(color @ 40..=47) => {
                    let palette_offset = (color - 40) as u8;
                    self.current_style.bg = Some(TerminalRgb {
                        r: 0x20 + palette_offset.saturating_mul(0x18),
                        g: 0x24 + palette_offset.saturating_mul(0x14),
                        b: 0x2C + palette_offset.saturating_mul(0x10),
                    });
                }
                Some(38 | 48 | 58) => {
                    let is_bg = code == Some(48);
                    match codes.get(idx + 1).copied().flatten() {
                        Some(2) => {
                            if is_bg
                                && let (Some(Some(r)), Some(Some(g)), Some(Some(b))) =
                                    (codes.get(idx + 2), codes.get(idx + 3), codes.get(idx + 4))
                                && let (Ok(r), Ok(g), Ok(b)) =
                                    (u8::try_from(*r), u8::try_from(*g), u8::try_from(*b))
                            {
                                self.current_style.bg = Some(TerminalRgb { r, g, b });
                            }
                            idx = idx.saturating_add(4);
                        }
                        Some(5) => {
                            idx = idx.saturating_add(2);
                        }
                        _ => {}
                    }
                }
                Some(49) => self.current_style.bg = None,
                _ => {}
            }
            idx = idx.saturating_add(1);
        }
    }

    /// Moves the simulated cursor to a 1-based `CSI row;col H` position, clamped to the viewport.
    fn apply_cursor_position(&mut self, params: &[u8]) {
        let Ok(list) = std::str::from_utf8(params) else {
            return;
        };
        let mut parts = list.split(';');
        let row_1based = parts
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(1)
            .max(1);
        let col_1based = parts
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(1)
            .max(1);
        self.cursor_row = row_1based
            .saturating_sub(1)
            .min(self.size.rows().saturating_sub(1));
        self.cursor_col = col_1based
            .saturating_sub(1)
            .min(self.size.cols().saturating_sub(1));
        self.pending_wrap = false;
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
                        {
                            let (code, value) = osc_body.split_once(';').unwrap_or((osc_body, ""));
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
                                "10" => {
                                    if let Some(rgb) = parse_osc_color_value(value) {
                                        self.osc_fg_override = Some(rgb);
                                    }
                                }
                                "11" => {
                                    if let Some(rgb) = parse_osc_color_value(value) {
                                        self.osc_bg_override = Some(rgb);
                                    }
                                }
                                "12" => {
                                    if let Some(rgb) = parse_osc_color_value(value) {
                                        self.osc_cursor_override = Some(rgb);
                                    }
                                }
                                "110" => self.osc_fg_override = None,
                                "111" => self.osc_bg_override = None,
                                "112" => self.osc_cursor_override = None,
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
                                b'H' | b'f' => self.apply_cursor_position(params),
                                b'm' => self.apply_sgr(params),
                                b'h' => self.apply_dec_private_modes(params, true),
                                b'l' => self.apply_dec_private_modes(params, false),
                                b'u' => self.apply_kitty_keyboard_mode(params),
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
        let (mut new_cells, mut new_meta) =
            Self::blank_grid(size.cols(), size.rows(), &mut self.next_row_id);
        let old_cols = usize::from(self.size.cols());
        let new_cols = usize::from(size.cols());
        let copy_cols = old_cols.min(new_cols);
        let copy_rows = self.row_meta.len().min(new_meta.len());
        let same_width = old_cols == new_cols;

        for row_idx in 0..copy_rows {
            let old_start = row_idx * old_cols;
            let new_start = row_idx * new_cols;
            if let (Some(src), Some(dst)) = (
                self.cells.get(old_start..old_start + copy_cols),
                new_cells.get_mut(new_start..new_start + copy_cols),
            ) {
                dst.copy_from_slice(src);
            }
            if let (Some(&old_meta), Some(new_meta_entry)) =
                (self.row_meta.get(row_idx), new_meta.get_mut(row_idx))
            {
                new_meta_entry.row_id = old_meta.row_id;
                new_meta_entry.row_generation = self.bump_generation();
                new_meta_entry.wrapped = same_width && old_meta.wrapped;
                new_meta_entry.has_bg_or_inverse = old_meta.has_bg_or_inverse;
            }
        }
        if size.rows() < self.size.rows()
            && let Some(last_meta) = new_meta.last_mut()
        {
            // Clear any dangling soft-wrap flag on the truncated bottom row.
            last_meta.wrapped = false;
        }
        self.size = size;
        self.cells = new_cells;
        self.row_meta = new_meta;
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
        let (cursor_style, cursor_blinking, mut palette) = match &self.applied_config {
            Some(cfg) => (
                cfg.cursor_style,
                cfg.cursor_blink.unwrap_or(false),
                TerminalPalette {
                    default_fg: TerminalRgb::from_u32(cfg.default_fg),
                    default_bg: TerminalRgb::from_u32(cfg.default_bg),
                    cursor: cfg.cursor_color.map(TerminalRgb::from_u32),
                },
            ),
            None => (
                TerminalCursorStyle::Block,
                false,
                TerminalPalette::default(),
            ),
        };
        if let Some(fg) = self.osc_fg_override {
            palette.default_fg = fg;
        }
        if let Some(bg) = self.osc_bg_override {
            palette.default_bg = bg;
        }
        if let Some(cursor) = self.osc_cursor_override {
            palette.cursor = Some(cursor);
        }
        Ok(TerminalSnapshot {
            cols: self.size.cols(),
            rows: self.size.rows(),
            cells: self.cells.clone(),
            row_meta: self.row_meta.clone(),
            graphemes: Vec::new(),
            cursor: TerminalCursor {
                col: self.cursor_col,
                row: self.cursor_row,
                visible: self.cursor_visible,
                style: cursor_style,
                blinking: cursor_blinking,
                at_wide_tail: false,
            },
            palette,
            scrollback: TerminalScrollback::default(),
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

    fn kitty_keyboard_flags(&self) -> Result<u8, CoreError> {
        Ok(self.kitty_keyboard_stack.last().copied().unwrap_or(0))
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

    fn recent_text_lines(&mut self, max_lines: usize) -> Result<Vec<String>, CoreError> {
        if max_lines == 0 {
            return Ok(Vec::new());
        }
        if self.alternate_screen {
            return self.tail_visible_lines(max_lines);
        }
        let snapshot = self.snapshot_shared()?;
        let mut combined: Vec<String> = Vec::with_capacity(
            self.scrollback_lines
                .len()
                .saturating_add(snapshot.row_count()),
        );
        combined.extend(self.scrollback_lines.iter().cloned());
        combined.extend(snapshot.logical_lines());
        let Some(last_non_empty) = combined.iter().rposition(|line| !line.is_empty()) else {
            return Ok(Vec::new());
        };
        let end = last_non_empty + 1;
        let start = end.saturating_sub(max_lines);
        Ok(combined[start..end].to_vec())
    }

    fn apply_terminal_config(&mut self, config: &TerminalVtConfig) {
        self.applied_config = Some(config.clone());
    }
}

/// Parses an OSC 10/11/12 `#RRGGBB` or `rgb:RR/GG/BB` color value for `SimTerminalBackend`.
#[cfg(any(test, feature = "sim"))]
fn parse_osc_color_value(raw: &str) -> Option<TerminalRgb> {
    let trimmed = raw.trim();
    if let Some(rgb) = crate::theme::parse_hex_rgb_color(trimmed) {
        return Some(TerminalRgb::from_u32(rgb));
    }
    let body = trimmed.strip_prefix("rgb:")?;
    let mut parts = body.split('/');
    let r = parse_osc_channel(parts.next()?)?;
    let g = parse_osc_channel(parts.next()?)?;
    let b = parse_osc_channel(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(TerminalRgb { r, g, b })
}

#[cfg(any(test, feature = "sim"))]
fn parse_osc_channel(raw: &str) -> Option<u8> {
    if raw.len() == 2 {
        u8::from_str_radix(raw, 16).ok()
    } else if raw.len() == 4 {
        u16::from_str_radix(raw, 16).ok().map(|v| (v >> 8) as u8)
    } else {
        None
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
