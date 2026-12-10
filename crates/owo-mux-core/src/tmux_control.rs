use std::collections::BTreeSet;
use std::fmt;

use crate::error::CoreError;
use crate::simd;
use crate::terminal::TerminalSize;

/// In-band Device Control String sequence emitted when entering `tmux -CC` control mode.
const TMUX_DCS_CONTROL_ENTRY: &[u8] = b"\x1bP1000p";
/// In-band Device Control String terminator emitted when leaving `tmux -CC` control mode.
const TMUX_DCS_CONTROL_EXIT: &[u8] = b"\x1b\\";
/// Upper bound on a single control-mode line (1 MiB) so malformed streams cannot exhaust memory.
const MAX_TMUX_CONTROL_LINE_BYTES: usize = 1024 * 1024;
/// Upper bound on retained `TmuxControlParser::line_buffer` heap capacity across lines so a rare
/// multi-hundred-KiB split line does not pin idle RSS for the lifetime of the connection.
const MAX_RETAINED_LINE_BUFFER_CAPACITY: usize = 64 * 1024;
/// Maximum raw input bytes encoded per `send-keys -H` command so large pastes fit tmux command buffers.
const MAX_SEND_KEYS_HEX_CHUNK_BYTES: usize = 256;
/// Default `refresh-client -f pause-after=<secs>` threshold preventing chatty panes from stalling Ctrl-C.
pub const DEFAULT_PAUSE_AFTER_SECS: u32 = 5;
/// Fallback login shell used when `$SHELL` is unset or empty on macOS (`PROG-051`, `RULE-027`).
pub const DEFAULT_FALLBACK_LOGIN_SHELL: &str = "/bin/zsh";
/// Bit flag on `%begin`/`%end`/`%error` indicating a command originated from the control client stdin.
const TMUX_CLIENT_COMMAND_FLAG: u64 = 1;
/// Byte length of a tmux octal escape (`\` plus 3 octal digits).
const OCTAL_ESCAPE_BYTE_LEN: usize = 4;
/// Input byte width decoded per ARM64 NEON `vld4q_u8` pass (`16` consecutive 4-byte `\ooo` escapes).
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
const NEON_OCTAL_INPUT_BYTES: usize = 64;
/// Output byte width produced per ARM64 NEON `vld4q_u8` pass (`16` decoded bytes).
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
const NEON_OCTAL_OUTPUT_BYTES: usize = 16;
/// Separator between `%extended-output` header metadata and its octal-encoded payload.
const EXTENDED_OUTPUT_SEPARATOR: &[u8] = b" : ";
/// ASCII Escape byte (`ESC`) starting tmux DCS passthrough wrappers.
const ASCII_ESC: u8 = 0x1B;
/// Bitmask for valid high octal digits (`0..=3`) so `\000`..=`\377` fits in `u8`.
const OCTAL_HIGH_DIGIT_MASK: u8 = 0b11;
/// Bitmask for valid middle and low octal digits (`0..=7`).
const OCTAL_DIGIT_MASK: u8 = 0b111;
/// Left shift for the high octal digit in a 3-digit byte escape.
const OCTAL_HIGH_SHIFT: u8 = 6;
/// Left shift for the middle octal digit in a 3-digit byte escape.
const OCTAL_MID_SHIFT: u8 = 3;
/// Base byte capacity reserved for the `send-keys -t <pane> -H` command prefix.
const SEND_KEYS_CMD_PREFIX_CAPACITY: usize = 24;
/// Formatted width of each hex byte (`" xx"`).
const HEX_BYTE_FORMAT_LEN: usize = 3;
/// Prefix used by `tmux` when wrapping raw escape sequences under `allow-passthrough`.
const TMUX_DCS_PASSTHROUGH_PREFIX: &[u8] = b"\x1bPtmux;";
/// Safety cap on decoded bytes streamed inside a single `\x1bPtmux;...\x1b\\` passthrough frame (4 MiB).
const MAX_PASSTHROUGH_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Format string queried via `display-message` immediately before `capture-pane` to restore pane modes and cursor.
const TMUX_PANE_MODES_FORMAT_STRING: &str = concat!(
    "#{alternate_on}\t#{cursor_x}\t#{cursor_y}\t#{cursor_flag}\t",
    "#{bracket_paste_flag}\t#{keypad_cursor_flag}\t#{keypad_flag}\t",
    "#{mouse_standard_flag}\t#{mouse_button_flag}\t#{mouse_all_flag}\t",
    "#{mouse_sgr_flag}\t#{mouse_utf8_flag}\t#{wrap_flag}\t#{insert_flag}\t",
    "#{pane_height}"
);
/// Minimum number of tab-separated columns accepted in a `list-panes` row (legacy 11-column format without `#{pane_title}`).
const PANE_LIST_MIN_COLUMN_COUNT: usize = 11;
/// Maximum number of tab-separated fields split from a `list-panes` row (`11` legacy fields plus optional trailing `#{pane_title}`).
const PANE_LIST_MAX_COLUMN_COUNT: usize = 12;
/// POSIX shell exit-code offset for signal-terminated processes (`128 + signal`).
const SIGNAL_EXIT_CODE_OFFSET: i32 = 128;
/// Format string used for `list-panes` and `new-window -P` so pane discovery, exit parsing, and title-based agent detection stay in sync.
const TMUX_PANE_FORMAT_STRING: &str = concat!(
    "#{session_id}\t#{session_name}\t#{window_id}\t#{window_name}\t",
    "#{pane_id}\t#{pane_current_path}\t#{pane_dead}\t#{pane_dead_status}\t",
    "#{pane_dead_signal}\t#{pane_pid}\t#{pane_current_command}\t#{pane_title}"
);

/// Typed wire-protocol and command-encoding errors for `tmux` Control Mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxProtocolError {
    /// A tmux pane identifier did not match `%<digits>`.
    InvalidPaneId(String),
    /// A tmux window identifier did not match `@<digits>`.
    InvalidWindowId(String),
    /// An argument contained a control character or invalid combination that cannot be framed safely.
    InvalidCommandArgument { argument: String, reason: String },
    /// An octal escape inside `%output` or `%extended-output` was truncated, non-octal, or > 0o377.
    InvalidOctalEscape { escape: String },
    /// A `%...` notification line did not match the documented control-mode syntax.
    MalformedNotification { line: String, reason: String },
    /// Saw `%end`/`%error` without a matching open `%begin` block.
    UnexpectedBlockDelimiter { line: String },
    /// A control-mode line exceeded the maximum allowed line size.
    LineTooLong { max_bytes: usize },
    /// A tab-delimited row returned by `list-panes` / `new-window -P` could not be parsed.
    InvalidPaneRow { line: String, reason: String },
}

impl fmt::Display for TmuxProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPaneId(id) => write!(f, "invalid tmux pane id: {id:?}"),
            Self::InvalidWindowId(id) => write!(f, "invalid tmux window id: {id:?}"),
            Self::InvalidCommandArgument { argument, reason } => {
                write!(f, "invalid tmux command argument {argument:?}: {reason}")
            }
            Self::InvalidOctalEscape { escape } => {
                write!(f, "invalid tmux octal escape sequence: {escape:?}")
            }
            Self::MalformedNotification { line, reason } => {
                write!(f, "malformed tmux notification ({reason}): {line:?}")
            }
            Self::UnexpectedBlockDelimiter { line } => {
                write!(f, "unexpected tmux block delimiter: {line:?}")
            }
            Self::LineTooLong { max_bytes } => {
                write!(f, "tmux control line exceeded limit of {max_bytes} bytes")
            }
            Self::InvalidPaneRow { line, reason } => {
                write!(f, "invalid tmux pane row ({reason}): {line:?}")
            }
        }
    }
}

impl std::error::Error for TmuxProtocolError {}

impl From<TmuxProtocolError> for CoreError {
    fn from(value: TmuxProtocolError) -> Self {
        CoreError::backend("tmux control protocol", value.to_string())
    }
}

/// A synchronous `%begin ... %end` (or `%error`) command response block from `tmux`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxCommandBlock {
    pub timestamp: u64,
    pub command_number: u64,
    pub flags: u64,
    pub lines: Vec<String>,
    pub is_error: bool,
}

impl TmuxCommandBlock {
    /// Returns `true` when this block answered a command written on control-mode stdin (`flags & 1`).
    ///
    /// Startup attach/new-session blocks carry `flags == 0` and must not be paired with client stdin commands.
    pub const fn is_client_command(&self) -> bool {
        (self.flags & TMUX_CLIENT_COMMAND_FLAG) != 0
    }
}

/// Parsed payload of a `%layout-change` asynchronous notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxLayoutChange {
    pub window_id: String,
    pub layout: String,
    pub visible_layout: Option<String>,
    pub flags: Option<String>,
}

/// Events produced incrementally by `TmuxControlParser`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxControlEvent {
    ControlModeEntered,
    ControlModeExited,
    CommandResponse(TmuxCommandBlock),
    Output {
        pane_id: String,
        bytes: Vec<u8>,
    },
    ExtendedOutput {
        pane_id: String,
        age_ms: u64,
        bytes: Vec<u8>,
    },
    WindowAdd {
        window_id: String,
    },
    WindowClose {
        window_id: String,
    },
    WindowRenamed {
        window_id: String,
        name: String,
    },
    LayoutChange(TmuxLayoutChange),
    SessionChanged {
        session_id: String,
        session_name: String,
    },
    SessionsChanged,
    SessionRenamed {
        session_name: String,
    },
    Pause {
        pane_id: String,
    },
    Continue {
        pane_id: String,
    },
    Exit {
        reason: Option<String>,
    },
    Other {
        kind: String,
        payload: String,
    },
}

/// Snapshot metadata for a single remote `tmux` pane returned by `list-panes` or `new-window -P`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxPaneInfo {
    pub session_id: String,
    pub session_name: String,
    pub window_id: String,
    pub window_name: String,
    pub pane_id: String,
    pub working_directory: Option<String>,
    pub is_dead: bool,
    pub dead_status: Option<i32>,
    pub dead_signal: Option<i32>,
    pub pane_pid: Option<u32>,
    pub current_command: Option<String>,
    pub pane_title: Option<String>,
}

impl TmuxPaneInfo {
    /// Resolves the effective POSIX exit code for a dead pane, mapping signal termination to `128 + signal`.
    pub fn effective_exit_code(&self) -> Option<i32> {
        self.dead_status.or_else(|| {
            self.dead_signal
                .and_then(|signal| SIGNAL_EXIT_CODE_OFFSET.checked_add(signal))
        })
    }
}

/// Snapshot of remote `tmux` pane terminal modes and cursor state queried before `capture-pane`.
///
/// Each field is optional so older `tmux` servers that omit newer format variables degrade
/// gracefully instead of aborting resync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TmuxPaneModes {
    /// `#{alternate_on}`: alternate screen buffer active (`DECSET 1049`).
    pub alternate_on: Option<bool>,
    /// `#{cursor_x}`: 0-based cursor column within the visible pane.
    pub cursor_x: Option<u16>,
    /// `#{cursor_y}`: 0-based cursor row within the visible pane.
    pub cursor_y: Option<u16>,
    /// `#{cursor_flag}`: cursor visible (`DECTCEM`, `DECSET 25`).
    pub cursor_visible: Option<bool>,
    /// `#{bracket_paste_flag}`: bracketed paste mode (`DECSET 2004`).
    pub bracket_paste: Option<bool>,
    /// `#{keypad_cursor_flag}`: application cursor keys (`DECCKM`, `DECSET 1`).
    pub keypad_cursor: Option<bool>,
    /// `#{keypad_flag}`: application keypad mode (`DECKPAM` / `DECKPNM`).
    pub keypad_application: Option<bool>,
    /// `#{mouse_standard_flag}`: X10/VT200 mouse button tracking (`DECSET 1000`).
    pub mouse_standard: Option<bool>,
    /// `#{mouse_button_flag}`: button-event mouse tracking (`DECSET 1002`).
    pub mouse_button: Option<bool>,
    /// `#{mouse_all_flag}`: any-event mouse tracking (`DECSET 1003`).
    pub mouse_all: Option<bool>,
    /// `#{mouse_sgr_flag}`: SGR extended mouse coordinates (`DECSET 1006`).
    pub mouse_sgr: Option<bool>,
    /// `#{mouse_utf8_flag}`: UTF-8 extended mouse coordinates (`DECSET 1005`).
    pub mouse_utf8: Option<bool>,
    /// `#{wrap_flag}`: auto-wrap mode (`DECAWM`, `DECSET 7`).
    pub wrap: Option<bool>,
    /// `#{insert_flag}`: insert mode (`IRM`, `SM 4` / `RM 4`).
    pub insert: Option<bool>,
    /// `#{pane_height}`: visible pane height in rows.
    pub pane_height: Option<u16>,
}

impl TmuxPaneModes {
    /// Appends VT escape sequences restoring every known terminal mode, cursor visibility, and cursor position.
    ///
    /// Mutually exclusive mouse tracking (`1000`/`1002`/`1003`) and encoding (`1005`/`1006`) resets
    /// are emitted before enables so a trailing `DECRST` cannot clobber an active mode.
    pub fn append_restore_modes_vt(&self, out: &mut Vec<u8>) {
        if let Some(enabled) = self.bracket_paste {
            out.extend_from_slice(if enabled { b"\x1b[?2004h" } else { b"\x1b[?2004l" });
        }
        if let Some(enabled) = self.keypad_cursor {
            out.extend_from_slice(if enabled { b"\x1b[?1h" } else { b"\x1b[?1l" });
        }
        if let Some(enabled) = self.keypad_application {
            out.extend_from_slice(if enabled { b"\x1b=" } else { b"\x1b>" });
        }

        let mouse_tracking = [
            (self.mouse_standard, &b"\x1b[?1000l"[..], &b"\x1b[?1000h"[..]),
            (self.mouse_button, &b"\x1b[?1002l"[..], &b"\x1b[?1002h"[..]),
            (self.mouse_all, &b"\x1b[?1003l"[..], &b"\x1b[?1003h"[..]),
        ];
        // Emit mouse tracking resets before enables because 1000/1002/1003 are mutually exclusive.
        for &(flag, reset, _) in &mouse_tracking {
            if flag == Some(false) {
                out.extend_from_slice(reset);
            }
        }
        for &(flag, _, set) in &mouse_tracking {
            if flag == Some(true) {
                out.extend_from_slice(set);
            }
        }

        let mouse_encoding = [
            (self.mouse_utf8, &b"\x1b[?1005l"[..], &b"\x1b[?1005h"[..]),
            (self.mouse_sgr, &b"\x1b[?1006l"[..], &b"\x1b[?1006h"[..]),
        ];
        for &(flag, reset, _) in &mouse_encoding {
            if flag == Some(false) {
                out.extend_from_slice(reset);
            }
        }
        for &(flag, _, set) in &mouse_encoding {
            if flag == Some(true) {
                out.extend_from_slice(set);
            }
        }

        if let Some(enabled) = self.wrap {
            out.extend_from_slice(if enabled { b"\x1b[?7h" } else { b"\x1b[?7l" });
        }
        if let Some(enabled) = self.insert {
            out.extend_from_slice(if enabled { b"\x1b[4h" } else { b"\x1b[4l" });
        }
        if let Some(visible) = self.cursor_visible {
            out.extend_from_slice(if visible { b"\x1b[?25h" } else { b"\x1b[?25l" });
        }
        if let (Some(x), Some(y)) = (self.cursor_x, self.cursor_y) {
            use std::io::Write;
            let row = y.saturating_add(1);
            let col = x.saturating_add(1);
            let _ = write!(out, "\x1b[{row};{col}H");
        }
    }
}

/// Recovery commands generated when a remote pane triggers `%pause` under `pause-after` flow control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxPauseRecovery {
    pub capture_command: String,
    pub continue_command: String,
}

/// In-progress `%begin ... %end/%error` command response block accumulated by `TmuxControlParser`.
#[derive(Debug, Clone)]
struct ActiveBlock {
    /// Server epoch timestamp parsed from the `%begin` header.
    timestamp: u64,
    /// Monotonic tmux command number parsed from the `%begin` header.
    command_number: u64,
    /// Protocol flags parsed from the `%begin` header.
    flags: u64,
    /// Response body lines collected between `%begin` and `%end`/`%error`.
    lines: Vec<String>,
}

/// Incremental, streaming parser for `tmux -C` / `tmux -CC` stdout byte streams.
#[derive(Debug, Default)]
pub struct TmuxControlParser {
    line_buffer: Vec<u8>,
    active_block: Option<ActiveBlock>,
}

impl TmuxControlParser {
    /// Creates an empty control-mode stream parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds an arbitrary chunk of stdout bytes and returns all complete events parsed so far.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<TmuxControlEvent>, TmuxProtocolError> {
        let mut events = Vec::new();
        let mut cursor = 0usize;

        while cursor < chunk.len() {
            let remaining = &chunk[cursor..];
            match simd::find_byte(remaining, b'\n') {
                Some(newline_offset) => {
                    let segment = &remaining[..newline_offset];
                    if self.line_buffer.is_empty() {
                        if segment.len() > MAX_TMUX_CONTROL_LINE_BYTES {
                            return Err(TmuxProtocolError::LineTooLong {
                                max_bytes: MAX_TMUX_CONTROL_LINE_BYTES,
                            });
                        }
                        parse_complete_line(&mut self.active_block, segment, &mut events)?;
                    } else {
                        self.append_to_line_buffer(segment)?;
                        let result = parse_complete_line(
                            &mut self.active_block,
                            &self.line_buffer,
                            &mut events,
                        );
                        self.clear_line_buffer();
                        result?;
                    }
                    cursor += newline_offset + 1;
                }
                None => {
                    self.append_to_line_buffer(remaining)?;
                    break;
                }
            }
        }

        // Handle a bare DCS exit sequence (`\x1b\\`) with no trailing newline.
        if self.active_block.is_none() && self.line_buffer.as_slice() == TMUX_DCS_CONTROL_EXIT {
            self.clear_line_buffer();
            events.push(TmuxControlEvent::ControlModeExited);
        }

        Ok(events)
    }

    /// Flushes any trailing buffered line on stream EOF.
    pub fn finish(&mut self) -> Result<Vec<TmuxControlEvent>, TmuxProtocolError> {
        let mut events = Vec::new();
        if !self.line_buffer.is_empty() {
            let result =
                parse_complete_line(&mut self.active_block, &self.line_buffer, &mut events);
            self.clear_line_buffer();
            result?;
        }
        Ok(events)
    }

    /// Appends `segment` to `self.line_buffer` while enforcing `MAX_TMUX_CONTROL_LINE_BYTES`.
    fn append_to_line_buffer(&mut self, segment: &[u8]) -> Result<(), TmuxProtocolError> {
        if self
            .line_buffer
            .len()
            .checked_add(segment.len())
            .is_none_or(|total| total > MAX_TMUX_CONTROL_LINE_BYTES)
        {
            self.clear_line_buffer();
            return Err(TmuxProtocolError::LineTooLong {
                max_bytes: MAX_TMUX_CONTROL_LINE_BYTES,
            });
        }
        self.line_buffer.extend_from_slice(segment);
        Ok(())
    }

    /// Clears `self.line_buffer` while reusing capacity up to `MAX_RETAINED_LINE_BUFFER_CAPACITY`.
    fn clear_line_buffer(&mut self) {
        self.line_buffer.clear();
        if self.line_buffer.capacity() > MAX_RETAINED_LINE_BUFFER_CAPACITY {
            self.line_buffer
                .shrink_to(MAX_RETAINED_LINE_BUFFER_CAPACITY);
        }
    }
}

/// Parses one complete newline-terminated control-mode wire line into block state or `TmuxControlEvent`s.
fn parse_complete_line(
    active_block: &mut Option<ActiveBlock>,
    raw_line: &[u8],
    events: &mut Vec<TmuxControlEvent>,
) -> Result<(), TmuxProtocolError> {
    let mut slice = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);

    if active_block.is_none() {
        // Strip in-band `-CC` DCS entry sequences even when concatenated onto the first line.
        while let Some(rest) = slice.strip_prefix(TMUX_DCS_CONTROL_ENTRY) {
            events.push(TmuxControlEvent::ControlModeEntered);
            slice = rest;
        }
        if slice == TMUX_DCS_CONTROL_EXIT {
            events.push(TmuxControlEvent::ControlModeExited);
            return Ok(());
        }
        if slice.is_empty() {
            return Ok(());
        }
    }

    if let Some(block) = active_block.as_mut() {
        if let Ok(line_str) = std::str::from_utf8(slice)
            && let Some((is_error, rest)) = strip_block_closer_prefix(line_str)
            && let Ok((timestamp, command_number, flags)) = parse_block_header(line_str, rest)
            && timestamp == block.timestamp
            && command_number == block.command_number
            && flags == block.flags
        {
            if let Some(finished) = active_block.take() {
                events.push(TmuxControlEvent::CommandResponse(TmuxCommandBlock {
                    timestamp: finished.timestamp,
                    command_number: finished.command_number,
                    flags: finished.flags,
                    lines: finished.lines,
                    is_error,
                }));
            }
            return Ok(());
        }

        let text = String::from_utf8_lossy(slice).into_owned();
        block.lines.push(text);
        return Ok(());
    }

    if let Some(rest) = slice.strip_prefix(b"%output ") {
        events.push(parse_output_notification(rest)?);
        return Ok(());
    }
    if let Some(rest) = slice.strip_prefix(b"%extended-output ") {
        events.push(parse_extended_output_notification(rest)?);
        return Ok(());
    }

    let line = String::from_utf8_lossy(slice);
    if let Some(rest) = line.strip_prefix("%begin ") {
        let (timestamp, command_number, flags) = parse_block_header(&line, rest)?;
        *active_block = Some(ActiveBlock {
            timestamp,
            command_number,
            flags,
            lines: Vec::new(),
        });
        return Ok(());
    }
    if strip_block_closer_prefix(&line).is_some() {
        return Err(TmuxProtocolError::UnexpectedBlockDelimiter {
            line: line.into_owned(),
        });
    }

    if let Some(event) = parse_text_notification(&line)? {
        events.push(event);
    }
    Ok(())
}

/// Decodes tmux control-mode octal escapes (`\ooo`) into raw terminal bytes.
///
/// Uses an ARM64 NEON `vld4q_u8` (`LD4`) 64-to-16 fast path for consecutive escape runs on Apple
/// Silicon, a tight scalar consecutive-escape loop for 4–63 B runs, and a portable scalar fallback
/// elsewhere (`PROG-095`). Preserves raw UTF-8 and ANSI/OSC bytes intact while rejecting malformed
/// or out-of-range escapes.
pub fn decode_tmux_octal_bytes(input: &[u8]) -> Result<Vec<u8>, TmuxProtocolError> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        decode_tmux_octal_bytes_impl::<true>(input)
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        decode_tmux_octal_bytes_impl::<false>(input)
    }
}

/// Portable scalar reference decoder for tmux control-mode octal escapes (`PROG-095`).
#[cfg(test)]
fn decode_tmux_octal_bytes_scalar(input: &[u8]) -> Result<Vec<u8>, TmuxProtocolError> {
    decode_tmux_octal_bytes_impl::<false>(input)
}

/// Shared outer octal-unescape driver parameterized by `USE_NEON` so literal jumping stays in one function (`RULE-027`).
#[inline]
fn decode_tmux_octal_bytes_impl<const USE_NEON: bool>(
    input: &[u8],
) -> Result<Vec<u8>, TmuxProtocolError> {
    let Some(first_slash) = simd::find_byte(input, b'\\') else {
        return Ok(input.to_vec());
    };

    let mut output = Vec::with_capacity(input.len());
    output.extend_from_slice(&input[..first_slash]);
    let mut index = first_slash;

    while index < input.len() {
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ))]
        if USE_NEON
            && input.len() - index >= NEON_OCTAL_INPUT_BYTES
            && input[index + OCTAL_ESCAPE_BYTE_LEN] == b'\\'
            && input[index + NEON_OCTAL_INPUT_BYTES - OCTAL_ESCAPE_BYTE_LEN] == b'\\'
        {
            decode_octal_runs_neon(input, &mut index, &mut output);
        }
        decode_consecutive_octal_escapes_scalar(input, &mut index, &mut output)?;
        if index >= input.len() {
            break;
        }
        match simd::find_byte(&input[index..], b'\\') {
            Some(next_rel) => {
                output.extend_from_slice(&input[index..index + next_rel]);
                index += next_rel;
            }
            None => {
                output.extend_from_slice(&input[index..]);
                break;
            }
        }
    }

    Ok(output)
}

/// Decodes all consecutive `\ooo` escapes starting at `input[*index]` into `output` using scalar math.
#[inline]
fn decode_consecutive_octal_escapes_scalar(
    input: &[u8],
    index: &mut usize,
    output: &mut Vec<u8>,
) -> Result<(), TmuxProtocolError> {
    while *index < input.len() && input[*index] == b'\\' {
        let remaining = &input[*index..];
        if remaining.len() < OCTAL_ESCAPE_BYTE_LEN {
            return Err(TmuxProtocolError::InvalidOctalEscape {
                escape: String::from_utf8_lossy(remaining).into_owned(),
            });
        }
        let decoded =
            decode_octal_escape(remaining[1], remaining[2], remaining[3]).ok_or_else(|| {
                TmuxProtocolError::InvalidOctalEscape {
                    escape: String::from_utf8_lossy(&remaining[..OCTAL_ESCAPE_BYTE_LEN])
                        .into_owned(),
                }
            })?;
        output.push(decoded);
        *index += OCTAL_ESCAPE_BYTE_LEN;
    }
    Ok(())
}

/// Decodes full 64-byte (`16 x \ooo`) consecutive octal blocks into `output`, stopping before any partial, literal, or invalid block.
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
#[inline]
fn decode_octal_runs_neon(input: &[u8], index: &mut usize, output: &mut Vec<u8>) {
    use std::arch::aarch64::{
        vandq_u8, vdupq_n_u8, veorq_u8, vld4q_u8, vmaxvq_u8, vorrq_u8, vshlq_n_u8, vst1q_u8,
        vsubq_u8,
    };

    let len = input.len();
    let ptr = input.as_ptr();
    let mut cursor = *index;

    // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`, the loop guard `len - cursor >= 64` keeps `ptr.add(cursor)` in bounds for the 64-byte `vld4q_u8` load (which supports arbitrary byte alignment), and `decoded_bytes` is a 16-byte stack array valid for `vst1q_u8`.
    unsafe {
        let slash_vec = vdupq_n_u8(b'\\');
        let zero_vec = vdupq_n_u8(b'0');
        let bad_high_mask = vdupq_n_u8(!OCTAL_HIGH_DIGIT_MASK);
        let bad_digit_mask = vdupq_n_u8(!OCTAL_DIGIT_MASK);

        while len - cursor >= NEON_OCTAL_INPUT_BYTES {
            let chunk = vld4q_u8(ptr.add(cursor));
            let slash_diff = veorq_u8(chunk.0, slash_vec);
            let high = vsubq_u8(chunk.1, zero_vec);
            let mid = vsubq_u8(chunk.2, zero_vec);
            let low = vsubq_u8(chunk.3, zero_vec);

            let bad_high = vandq_u8(high, bad_high_mask);
            let bad_mid = vandq_u8(mid, bad_digit_mask);
            let bad_low = vandq_u8(low, bad_digit_mask);
            let any_bad = vorrq_u8(vorrq_u8(slash_diff, bad_high), vorrq_u8(bad_mid, bad_low));

            if vmaxvq_u8(any_bad) != 0 {
                break;
            }

            let decoded = vorrq_u8(
                vorrq_u8(
                    vshlq_n_u8::<{ OCTAL_HIGH_SHIFT as i32 }>(high),
                    vshlq_n_u8::<{ OCTAL_MID_SHIFT as i32 }>(mid),
                ),
                low,
            );
            let mut decoded_bytes = [0u8; NEON_OCTAL_OUTPUT_BYTES];
            vst1q_u8(decoded_bytes.as_mut_ptr(), decoded);
            output.extend_from_slice(&decoded_bytes);
            cursor += NEON_OCTAL_INPUT_BYTES;
        }
    }

    *index = cursor;
}

/// Streaming state for `TmuxPassthroughUnwrapper`, using O(1) memory across chunk boundaries.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PassthroughState {
    #[default]
    Ground,
    /// Matched `1..TMUX_DCS_PASSTHROUGH_PREFIX.len()` leading bytes of `\x1bPtmux;`.
    MatchingPrefix(u8),
    /// Actively streaming decoded bytes inside `\x1bPtmux;...\x1b\\`.
    InBody {
        pending_esc: bool,
        body_bytes: usize,
    },
}

/// Stateful per-pane streaming unwrapper for `tmux` `allow-passthrough` DCS frames (`\x1bPtmux;...\x1b\\`).
///
/// Streams unwrapped body bytes directly to output in O(1) memory across arbitrary `%output` chunk
/// boundaries (with a 4 MiB safety cap on unterminated frames) so large OSC 52 clipboard payloads
/// never truncate.
#[derive(Debug, Default, Clone)]
pub struct TmuxPassthroughUnwrapper {
    state: PassthroughState,
}

impl TmuxPassthroughUnwrapper {
    /// Creates an empty passthrough unwrapper.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets any in-progress passthrough frame (called on reconnect or terminal resync).
    pub fn clear(&mut self) {
        self.state = PassthroughState::Ground;
    }

    /// Processes the next owned chunk of raw pane bytes, returning it untouched with zero allocation
    /// when in `Ground` state and no `\x1bPtmux;` frame or trailing partial prefix exists.
    pub fn feed(&mut self, chunk: Vec<u8>) -> Vec<u8> {
        if self.state == PassthroughState::Ground && find_passthrough_candidate(&chunk).is_none() {
            return chunk;
        }

        let mut output = Vec::with_capacity(chunk.len());
        let mut cursor = 0usize;
        while cursor < chunk.len() {
            match self.state {
                PassthroughState::Ground => match simd::find_byte(&chunk[cursor..], ASCII_ESC) {
                    Some(rel_esc) => {
                        let esc_pos = cursor + rel_esc;
                        output.extend_from_slice(&chunk[cursor..esc_pos]);
                        self.state = PassthroughState::MatchingPrefix(1);
                        cursor = esc_pos + 1;
                    }
                    None => {
                        output.extend_from_slice(&chunk[cursor..]);
                        break;
                    }
                },
                PassthroughState::MatchingPrefix(matched) => {
                    let matched_len = usize::from(matched);
                    let byte = chunk[cursor];
                    if byte == TMUX_DCS_PASSTHROUGH_PREFIX[matched_len] {
                        let next_matched = matched_len + 1;
                        cursor += 1;
                        if next_matched == TMUX_DCS_PASSTHROUGH_PREFIX.len() {
                            self.state = PassthroughState::InBody {
                                pending_esc: false,
                                body_bytes: 0,
                            };
                        } else {
                            self.state = PassthroughState::MatchingPrefix(next_matched as u8);
                        }
                    } else {
                        output.extend_from_slice(&TMUX_DCS_PASSTHROUGH_PREFIX[..matched_len]);
                        self.state = PassthroughState::Ground;
                    }
                }
                PassthroughState::InBody {
                    pending_esc: true,
                    body_bytes,
                } => {
                    let byte = chunk[cursor];
                    cursor += 1;
                    match byte {
                        // Doubled ESC inside tmux DCS passthrough represents a single inner ESC.
                        ASCII_ESC => {
                            output.push(ASCII_ESC);
                            let next_bytes = body_bytes.saturating_add(1);
                            self.state = if next_bytes > MAX_PASSTHROUGH_BODY_BYTES {
                                PassthroughState::Ground
                            } else {
                                PassthroughState::InBody {
                                    pending_esc: false,
                                    body_bytes: next_bytes,
                                }
                            };
                        }
                        // Single ESC followed by '\' terminates the outer DCS passthrough wrapper.
                        b'\\' => {
                            self.state = PassthroughState::Ground;
                        }
                        other => {
                            output.push(ASCII_ESC);
                            output.push(other);
                            let next_bytes = body_bytes.saturating_add(2);
                            self.state = if next_bytes > MAX_PASSTHROUGH_BODY_BYTES {
                                PassthroughState::Ground
                            } else {
                                PassthroughState::InBody {
                                    pending_esc: false,
                                    body_bytes: next_bytes,
                                }
                            };
                        }
                    }
                }
                PassthroughState::InBody {
                    pending_esc: false,
                    mut body_bytes,
                } => {
                    let remaining = &chunk[cursor..];
                    let literal_len =
                        simd::find_byte(remaining, ASCII_ESC).unwrap_or(remaining.len());
                    let next_bytes = body_bytes.saturating_add(literal_len);
                    if next_bytes > MAX_PASSTHROUGH_BODY_BYTES {
                        let emit_len = MAX_PASSTHROUGH_BODY_BYTES.saturating_sub(body_bytes);
                        output.extend_from_slice(&remaining[..emit_len]);
                        cursor += emit_len;
                        self.state = PassthroughState::Ground;
                        continue;
                    }
                    output.extend_from_slice(&remaining[..literal_len]);
                    body_bytes = next_bytes;
                    cursor += literal_len;
                    if cursor >= chunk.len() {
                        self.state = PassthroughState::InBody {
                            pending_esc: false,
                            body_bytes,
                        };
                        break;
                    }
                    if cursor + 1 >= chunk.len() {
                        self.state = PassthroughState::InBody {
                            pending_esc: true,
                            body_bytes,
                        };
                        break;
                    }
                    match chunk[cursor + 1] {
                        ASCII_ESC => {
                            output.push(ASCII_ESC);
                            cursor += 2;
                            body_bytes = body_bytes.saturating_add(1);
                            self.state = if body_bytes > MAX_PASSTHROUGH_BODY_BYTES {
                                PassthroughState::Ground
                            } else {
                                PassthroughState::InBody {
                                    pending_esc: false,
                                    body_bytes,
                                }
                            };
                        }
                        b'\\' => {
                            cursor += 2;
                            self.state = PassthroughState::Ground;
                        }
                        other => {
                            output.push(ASCII_ESC);
                            output.push(other);
                            cursor += 2;
                            body_bytes = body_bytes.saturating_add(2);
                            self.state = if body_bytes > MAX_PASSTHROUGH_BODY_BYTES {
                                PassthroughState::Ground
                            } else {
                                PassthroughState::InBody {
                                    pending_esc: false,
                                    body_bytes,
                                }
                            };
                        }
                    }
                }
            }
        }
        output
    }

    /// Flushes any trailing incomplete opener prefix or pending ESC byte on stream close.
    pub fn flush(&mut self) -> Vec<u8> {
        match std::mem::take(&mut self.state) {
            PassthroughState::Ground
            | PassthroughState::InBody {
                pending_esc: false, ..
            } => Vec::new(),
            PassthroughState::MatchingPrefix(matched) => {
                TMUX_DCS_PASSTHROUGH_PREFIX[..usize::from(matched)].to_vec()
            }
            PassthroughState::InBody {
                pending_esc: true, ..
            } => vec![ASCII_ESC],
        }
    }
}

/// Stateless convenience helper unwrapping complete `\x1bPtmux;...\x1b\\` wrappers from a single slice.
pub fn unwrap_tmux_passthrough_sequences(input: &[u8]) -> Vec<u8> {
    let mut unwrapper = TmuxPassthroughUnwrapper::new();
    let mut output = unwrapper.feed(input.to_vec());
    output.extend_from_slice(&unwrapper.flush());
    output
}

/// Encodes a `refresh-client -C` command for global or per-window (`@<id>:WxH`) viewport sizing.
pub fn encode_refresh_client_size(
    window_id: Option<&str>,
    size: TerminalSize,
) -> Result<String, TmuxProtocolError> {
    let cols = size.cols();
    let rows = size.rows();
    match window_id {
        Some(target_window_id) => {
            validate_window_id(target_window_id)?;
            Ok(format!(
                "refresh-client -C {target_window_id}:{cols}x{rows}\n"
            ))
        }
        None => Ok(format!("refresh-client -C {cols}x{rows}\n")),
    }
}

/// Encodes `refresh-client -f pause-after=<seconds>` to enable backpressure flow control.
pub fn encode_refresh_client_pause_after(seconds: u32) -> String {
    format!("refresh-client -f pause-after={seconds}\n")
}

/// Encodes `refresh-client -A '%<pane>:continue'` to resume a paused pane after snapshot recovery.
pub fn encode_continue_pane(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!("refresh-client -A '{pane_id}:continue'\n"))
}

/// Encodes raw input bytes as one or more binary-safe `send-keys -t %<pane> -H <hex...>` commands.
pub fn encode_send_keys_hex(pane_id: &str, bytes: &[u8]) -> Result<Vec<String>, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    if bytes.is_empty() {
        return Ok(Vec::new());
    }

    let mut commands = Vec::new();
    for chunk in bytes.chunks(MAX_SEND_KEYS_HEX_CHUNK_BYTES) {
        let mut command = String::with_capacity(
            SEND_KEYS_CMD_PREFIX_CAPACITY + pane_id.len() + chunk.len() * HEX_BYTE_FORMAT_LEN,
        );
        command.push_str("send-keys -t ");
        command.push_str(pane_id);
        command.push_str(" -H");
        for &byte in chunk {
            use std::fmt::Write;
            let _ = write!(&mut command, " {byte:02x}");
        }
        command.push('\n');
        commands.push(command);
    }

    Ok(commands)
}

/// Encodes `capture-pane -t %<pane> -p -e -J -S -` for scrollback + ANSI escape replay.
pub fn encode_capture_pane(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!("capture-pane -t {pane_id} -p -e -J -S -\n"))
}

/// Encodes `display-message` reading the pane's DECSET 2004 state, which `capture-pane` replay does not carry.
pub fn encode_bracket_paste_query(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!(
        "display-message -p -t {pane_id} '#{{bracket_paste_flag}}'\n"
    ))
}

/// Encodes `display-message` querying all terminal mode flags, cursor position, and height for `pane_id`.
pub fn encode_pane_modes_query(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!(
        "display-message -p -t {pane_id} '{TMUX_PANE_MODES_FORMAT_STRING}'\n"
    ))
}

/// Parses a tab-delimited `display-message` reply from `encode_pane_modes_query`.
///
/// Returns `None` when the reply is empty or contains no recognized values (for example on an
/// older `tmux` server or empty test stub), while preserving any subset of recognized columns.
pub fn parse_pane_modes(line: &str) -> Option<TmuxPaneModes> {
    if line.is_empty() || !line.contains('\t') {
        return None;
    }
    let cols: Vec<&str> = line.split('\t').collect();
    let flag = |idx: usize| -> Option<bool> {
        match cols.get(idx).copied().map(str::trim) {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        }
    };
    let num = |idx: usize| -> Option<u16> { cols.get(idx).copied()?.trim().parse::<u16>().ok() };

    let modes = TmuxPaneModes {
        alternate_on: flag(0),
        cursor_x: num(1),
        cursor_y: num(2),
        cursor_visible: flag(3),
        bracket_paste: flag(4),
        keypad_cursor: flag(5),
        keypad_application: flag(6),
        mouse_standard: flag(7),
        mouse_button: flag(8),
        mouse_all: flag(9),
        mouse_sgr: flag(10),
        mouse_utf8: flag(11),
        wrap: flag(12),
        insert: flag(13),
        pane_height: num(14),
    };
    (modes != TmuxPaneModes::default()).then_some(modes)
}

/// Encodes `list-panes -s -F ...` covering every pane in the attached remote `tmux` session.
///
/// Scoped to the attached session (`-s`) because `tmux` Control Mode only streams `%output`
/// and honors `refresh-client -C` for windows linked to the client's attached session.
pub fn encode_list_panes() -> String {
    format!("list-panes -s -F \"{TMUX_PANE_FORMAT_STRING}\"\n")
}

/// Encodes `new-window -P -F ...` to spawn a remote `tmux` window and atomically return its `TmuxPaneInfo` row.
pub fn encode_new_window(
    title: Option<&str>,
    working_directory: Option<&str>,
    program: Option<&str>,
    args: &[String],
) -> Result<String, TmuxProtocolError> {
    encode_new_window_with_env(title, working_directory, program, args, &[])
}

/// Encodes `new-window -P -F ...` with optional per-window `-e KEY=VALUE` environment bindings (`tmux >= 3.0`).
pub fn encode_new_window_with_env(
    title: Option<&str>,
    working_directory: Option<&str>,
    program: Option<&str>,
    args: &[String],
    env_vars: &[(&str, &str)],
) -> Result<String, TmuxProtocolError> {
    let mut command = format!("new-window -P -F \"{TMUX_PANE_FORMAT_STRING}\"");

    if let Some(window_title) = title {
        let trimmed = window_title.trim();
        if !trimmed.is_empty() {
            validate_no_control_or_tab_chars(trimmed)?;
            command.push_str(" -n ");
            command.push_str(&quote_tmux_arg(trimmed));
        }
    }

    if let Some(dir) = working_directory {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            validate_no_control_or_tab_chars(trimmed)?;
            command.push_str(" -c ");
            command.push_str(&encode_tmux_working_directory(trimmed));
        }
    }

    for &(key, value) in env_vars {
        let valid_key = !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && !key.as_bytes()[0].is_ascii_digit();
        if !valid_key {
            return Err(TmuxProtocolError::InvalidCommandArgument {
                argument: key.to_string(),
                reason: "environment variable name must be a valid POSIX identifier".into(),
            });
        }
        validate_no_control_or_tab_chars(value)?;
        command.push_str(" -e ");
        let binding = format!("{key}={value}");
        command.push_str(&quote_tmux_arg(&binding));
    }

    if let Some(executable) = program {
        let trimmed = executable.trim();
        if trimmed.is_empty() {
            return Err(TmuxProtocolError::InvalidCommandArgument {
                argument: executable.to_string(),
                reason: "program cannot be empty".into(),
            });
        }
        validate_no_control_chars(trimmed)?;
        command.push_str(" -- ");
        if args.is_empty() {
            // Single-argument `tmux new-window` runs via `/bin/sh -c`, so wrap with shell-safe `exec`.
            let shell_exec = format!("exec {}", quote_tmux_arg(trimmed));
            command.push_str(&quote_tmux_arg(&shell_exec));
        } else {
            command.push_str(&quote_tmux_arg(trimmed));
            for arg in args {
                validate_no_control_chars(arg)?;
                command.push(' ');
                command.push_str(&quote_tmux_arg(arg));
            }
        }
    } else if !args.is_empty() {
        // Match local PTY parity: `program: None` + `args` launches the remote user's login shell with `args`.
        let mut shell_exec = format!("exec \"${{SHELL:-{DEFAULT_FALLBACK_LOGIN_SHELL}}}\"");
        for arg in args {
            validate_no_control_chars(arg)?;
            shell_exec.push(' ');
            shell_exec.push_str(&quote_tmux_arg(arg));
        }
        command.push_str(" -- ");
        command.push_str(&quote_tmux_arg(&shell_exec));
    }

    command.push('\n');
    Ok(command)
}

/// Encodes a `-c` working directory for `tmux new-window`, preserving remote `~`/`~/` expansion and escaping `#` formats.
fn encode_tmux_working_directory(path: &str) -> String {
    if path == "~" {
        return "~".to_string();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        let trimmed_rest = rest.trim_start_matches('/');
        if trimmed_rest.is_empty() {
            return "~".to_string();
        }
        // Double `#` so `tmux new-window -c` does not expand format sequences like `#S` or `#(...)`.
        let escaped_rest = trimmed_rest.replace('#', "##");
        return format!("~/{}", quote_tmux_arg(&escaped_rest));
    }
    let escaped = path.replace('#', "##");
    quote_tmux_arg(&escaped)
}

/// Encodes `set-option -p -t %<pane> remain-on-exit on|off` so dead panes expose `pane_dead_status`.
pub fn encode_set_remain_on_exit(
    pane_id: &str,
    enabled: bool,
) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    let state = if enabled { "on" } else { "off" };
    Ok(format!(
        "set-option -p -t {pane_id} remain-on-exit {state}\n"
    ))
}

/// Encodes `kill-pane -t %<pane>` for explicitly closing a OwO Mux-spawned remote Session.
pub fn encode_kill_pane(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!("kill-pane -t {pane_id}\n"))
}

/// Encodes `detach-client` so the local app disconnects cleanly while remote `tmux` sessions keep running.
pub fn encode_detach_client() -> String {
    "detach-client\n".to_string()
}

/// Parses a single tab-delimited pane row returned by `encode_list_panes()` or `encode_new_window()`.
///
/// Accepts both legacy 11-column rows (`pane_title: None`) and 12-column rows carrying an optional
/// trailing `#{pane_title}` column (preserving any tabs inside the title itself via `splitn`).
pub fn parse_pane_row(line: &str) -> Result<TmuxPaneInfo, TmuxProtocolError> {
    let columns: Vec<&str> = line.splitn(PANE_LIST_MAX_COLUMN_COUNT, '\t').collect();
    if columns.len() < PANE_LIST_MIN_COLUMN_COUNT {
        return Err(TmuxProtocolError::InvalidPaneRow {
            line: line.to_string(),
            reason: format!(
                "expected {PANE_LIST_MIN_COLUMN_COUNT} or {PANE_LIST_MAX_COLUMN_COUNT} tab-separated columns, found {}",
                columns.len()
            ),
        });
    }

    let window_id = columns[2];
    validate_window_id(window_id)?;
    let pane_id = columns[4];
    validate_pane_id(pane_id)?;

    let is_dead = match columns[6] {
        "0" | "" => false,
        "1" => true,
        other => {
            return Err(TmuxProtocolError::InvalidPaneRow {
                line: line.to_string(),
                reason: format!("invalid pane_dead value: {other:?}"),
            });
        }
    };

    let dead_status = parse_optional_i32(columns[7], line, "pane_dead_status")?;
    let dead_signal = parse_optional_i32(columns[8], line, "pane_dead_signal")?;

    let pane_pid =
        if columns[9].trim().is_empty() {
            None
        } else {
            let pid = columns[9].trim().parse::<u32>().map_err(|_| {
                TmuxProtocolError::InvalidPaneRow {
                    line: line.to_string(),
                    reason: format!("invalid pane_pid: {:?}", columns[9]),
                }
            })?;
            Some(pid)
        };

    Ok(TmuxPaneInfo {
        session_id: columns[0].to_string(),
        session_name: columns[1].to_string(),
        window_id: window_id.to_string(),
        window_name: columns[3].to_string(),
        pane_id: pane_id.to_string(),
        working_directory: non_empty_string(columns[5]),
        is_dead,
        dead_status,
        dead_signal,
        pane_pid,
        current_command: non_empty_string(columns[10]),
        pane_title: columns.get(11).copied().and_then(non_empty_string),
    })
}

/// Parses tab-delimited pane rows returned by `encode_list_panes()` or `encode_new_window()`.
pub fn parse_pane_list(lines: &[String]) -> Result<Vec<TmuxPaneInfo>, TmuxProtocolError> {
    let mut panes = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        panes.push(parse_pane_row(line)?);
    }
    Ok(panes)
}

/// Single-quotes an argument safely for tmux command lines and POSIX shells.
pub(crate) fn quote_tmux_arg(value: &str) -> String {
    crate::input::shell_single_quote(value)
}

/// Validates a tmux pane identifier (`%<digits>`).
pub fn validate_pane_id(pane_id: &str) -> Result<(), TmuxProtocolError> {
    let Some(digits) = pane_id.strip_prefix('%') else {
        return Err(TmuxProtocolError::InvalidPaneId(pane_id.to_string()));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TmuxProtocolError::InvalidPaneId(pane_id.to_string()));
    }
    Ok(())
}

/// Validates a tmux window identifier (`@<digits>`).
pub fn validate_window_id(window_id: &str) -> Result<(), TmuxProtocolError> {
    let Some(digits) = window_id.strip_prefix('@') else {
        return Err(TmuxProtocolError::InvalidWindowId(window_id.to_string()));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TmuxProtocolError::InvalidWindowId(window_id.to_string()));
    }
    Ok(())
}

/// Tracks paused remote panes under `pause-after` flow control and emits typed recovery commands.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TmuxFlowController {
    paused_panes: BTreeSet<String>,
}

impl TmuxFlowController {
    /// Creates an empty flow-control tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when `pane_id` is currently paused awaiting snapshot recovery.
    pub fn is_paused(&self, pane_id: &str) -> bool {
        self.paused_panes.contains(pane_id)
    }

    /// Records `%pause %<pane_id>` and returns typed recovery commands (`capture-pane` + `continue`).
    ///
    /// Returns `Ok(None)` if recovery is already in flight for `pane_id`.
    pub fn on_pause(
        &mut self,
        pane_id: &str,
    ) -> Result<Option<TmuxPauseRecovery>, TmuxProtocolError> {
        validate_pane_id(pane_id)?;
        if !self.paused_panes.insert(pane_id.to_string()) {
            return Ok(None);
        }
        Ok(Some(TmuxPauseRecovery {
            capture_command: encode_capture_pane(pane_id)?,
            continue_command: encode_continue_pane(pane_id)?,
        }))
    }

    /// Clears paused state when tmux emits `%continue %<pane_id>`.
    pub fn on_continue(&mut self, pane_id: &str) {
        self.paused_panes.remove(pane_id);
    }

    /// Clears all tracked paused panes (called on disconnect/reconnect).
    pub fn clear(&mut self) {
        self.paused_panes.clear();
    }
}

/// Rejects NUL, CR, and LF control bytes in tmux command arguments.
fn validate_no_control_chars(value: &str) -> Result<(), TmuxProtocolError> {
    if value
        .bytes()
        .any(|byte| byte == 0 || byte == b'\n' || byte == b'\r')
    {
        return Err(TmuxProtocolError::InvalidCommandArgument {
            argument: value.to_string(),
            reason: "contains NUL or newline control character".into(),
        });
    }
    Ok(())
}

/// Rejects NUL, CR/LF, and TAB characters for fields echoed back inside tab-delimited `TMUX_PANE_FORMAT_STRING` rows.
fn validate_no_control_or_tab_chars(value: &str) -> Result<(), TmuxProtocolError> {
    validate_no_control_chars(value)?;
    if value.as_bytes().contains(&b'\t') {
        return Err(TmuxProtocolError::InvalidCommandArgument {
            argument: value.to_string(),
            reason: "contains tab character forbidden in tmux pane metadata".into(),
        });
    }
    Ok(())
}

/// Branchlessly decodes three ASCII octal digits (`\000`..=`\377`) into a byte, returning `None` if invalid or > 255.
///
/// Uses intentional unsigned `wrapping_sub(b'0')` so any ASCII byte `< b'0'` wraps into `>= 208`
/// and fails the bitmask check alongside bytes `> b'3'` / `> b'7'` (`PROG-072`).
#[inline]
fn decode_octal_escape(high_ascii: u8, mid_ascii: u8, low_ascii: u8) -> Option<u8> {
    let high = high_ascii.wrapping_sub(b'0');
    let mid = mid_ascii.wrapping_sub(b'0');
    let low = low_ascii.wrapping_sub(b'0');
    if (high & !OCTAL_HIGH_DIGIT_MASK) | (mid & !OCTAL_DIGIT_MASK) | (low & !OCTAL_DIGIT_MASK) != 0
    {
        return None;
    }
    Some((high << OCTAL_HIGH_SHIFT) | (mid << OCTAL_MID_SHIFT) | low)
}

/// Scans `chunk` by jumping between `ESC` bytes and returns the first offset starting a passthrough
/// frame (`\x1bPtmux;`) or a trailing strict prefix of it.
fn find_passthrough_candidate(chunk: &[u8]) -> Option<usize> {
    let mut cursor = 0usize;
    while let Some(rel_esc) = simd::find_byte(&chunk[cursor..], ASCII_ESC) {
        let esc_pos = cursor + rel_esc;
        let tail = &chunk[esc_pos..];
        if tail.starts_with(TMUX_DCS_PASSTHROUGH_PREFIX) || is_proper_prefix_of_passthrough(tail) {
            return Some(esc_pos);
        }
        cursor = esc_pos + 1;
    }
    None
}

/// Returns `true` when `tail` is a non-empty strict prefix of the `\x1bPtmux;` DCS passthrough opener.
fn is_proper_prefix_of_passthrough(tail: &[u8]) -> bool {
    !tail.is_empty()
        && tail.len() < TMUX_DCS_PASSTHROUGH_PREFIX.len()
        && TMUX_DCS_PASSTHROUGH_PREFIX.starts_with(tail)
}

/// Strips `%end ` or `%error ` from `line`, returning `(is_error, remainder)`.
fn strip_block_closer_prefix(line: &str) -> Option<(bool, &str)> {
    if let Some(rest) = line.strip_prefix("%end ") {
        Some((false, rest))
    } else {
        line.strip_prefix("%error ").map(|rest| (true, rest))
    }
}

/// Parses the three `u64` header fields (`timestamp`, `command_number`, `flags`) of a block delimiter line.
fn parse_block_header(line: &str, rest: &str) -> Result<(u64, u64, u64), TmuxProtocolError> {
    let mut parts = rest.split_whitespace();
    let timestamp = next_header_u64(&mut parts, line, "block timestamp")?;
    let command_number = next_header_u64(&mut parts, line, "command number")?;
    let flags = next_header_u64(&mut parts, line, "block flags")?;
    Ok((timestamp, command_number, flags))
}

/// Reads and parses the next whitespace-delimited `u64` field from a notification header.
fn next_header_u64<'a>(
    parts: &mut impl Iterator<Item = &'a str>,
    line: &str,
    label: &str,
) -> Result<u64, TmuxProtocolError> {
    let token = parts
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: format!("missing {label}"),
        })?;
    token
        .parse::<u64>()
        .map_err(|_| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: format!("invalid {label}"),
        })
}

/// Parses a `%output <pane_id> <octal_payload>` notification into `TmuxControlEvent::Output`.
fn parse_output_notification(rest: &[u8]) -> Result<TmuxControlEvent, TmuxProtocolError> {
    let space_pos = rest.iter().position(|&byte| byte == b' ').ok_or_else(|| {
        TmuxProtocolError::MalformedNotification {
            line: format!("%output {}", String::from_utf8_lossy(rest)),
            reason: "missing space separating pane id and payload".into(),
        }
    })?;
    let pane_id = std::str::from_utf8(&rest[..space_pos]).map_err(|_| {
        TmuxProtocolError::MalformedNotification {
            line: format!("%output {}", String::from_utf8_lossy(rest)),
            reason: "non-UTF-8 pane id".into(),
        }
    })?;
    validate_pane_id(pane_id)?;
    let encoded_payload = &rest[space_pos + 1..];
    let bytes = decode_tmux_octal_bytes(encoded_payload)?;
    Ok(TmuxControlEvent::Output {
        pane_id: pane_id.to_string(),
        bytes,
    })
}

/// Locates the `" : "` payload separator in a `%extended-output` notification using SIMD `b':'` scanning.
#[inline]
fn find_extended_output_separator(rest: &[u8]) -> Option<usize> {
    if rest.len() < EXTENDED_OUTPUT_SEPARATOR.len() {
        return None;
    }
    let search_end = rest.len() - 1;
    let mut cursor = 1usize;
    while cursor < search_end {
        let rel_colon = simd::find_byte(&rest[cursor..search_end], b':')?;
        let colon_pos = cursor + rel_colon;
        if rest[colon_pos - 1] == b' ' && rest[colon_pos + 1] == b' ' {
            return Some(colon_pos - 1);
        }
        cursor = colon_pos + 1;
    }
    None
}

/// Parses a `%extended-output <pane_id> <age_ms> ... : <octal_payload>` notification into `TmuxControlEvent::ExtendedOutput`.
fn parse_extended_output_notification(rest: &[u8]) -> Result<TmuxControlEvent, TmuxProtocolError> {
    let sep_pos = find_extended_output_separator(rest).ok_or_else(|| {
        TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {}", String::from_utf8_lossy(rest)),
            reason: "missing ' : ' payload separator".into(),
        }
    })?;

    let header = std::str::from_utf8(&rest[..sep_pos]).map_err(|_| {
        TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {}", String::from_utf8_lossy(rest)),
            reason: "non-UTF-8 extended-output header".into(),
        }
    })?;
    let mut fields = header.split_whitespace();
    let pane_id = fields
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {header}"),
            reason: "missing pane id".into(),
        })?;
    validate_pane_id(pane_id)?;
    let age_ms = next_header_u64(&mut fields, &format!("%extended-output {header}"), "age_ms")?;

    let encoded_payload = &rest[sep_pos + EXTENDED_OUTPUT_SEPARATOR.len()..];
    let bytes = decode_tmux_octal_bytes(encoded_payload)?;
    Ok(TmuxControlEvent::ExtendedOutput {
        pane_id: pane_id.to_string(),
        age_ms,
        bytes,
    })
}

/// Parses a non-output `%...` tmux control notification line, returning `Ok(None)` for non-notification text.
fn parse_text_notification(line: &str) -> Result<Option<TmuxControlEvent>, TmuxProtocolError> {
    if !line.starts_with('%') {
        return Ok(None);
    }

    let (kind, payload) = match line.split_once(' ') {
        Some((kind, rest)) => (kind, rest),
        None => (line, ""),
    };

    let event = match kind {
        "%window-add" => {
            let window_id = first_token(payload, line, "window id")?;
            validate_window_id(window_id)?;
            TmuxControlEvent::WindowAdd {
                window_id: window_id.to_string(),
            }
        }
        "%window-close" => {
            let window_id = first_token(payload, line, "window id")?;
            validate_window_id(window_id)?;
            TmuxControlEvent::WindowClose {
                window_id: window_id.to_string(),
            }
        }
        "%window-renamed" => {
            let (window_id, name) = payload.split_once(' ').ok_or_else(|| {
                TmuxProtocolError::MalformedNotification {
                    line: line.to_string(),
                    reason: "missing window name".into(),
                }
            })?;
            validate_window_id(window_id)?;
            TmuxControlEvent::WindowRenamed {
                window_id: window_id.to_string(),
                name: name.to_string(),
            }
        }
        "%layout-change" => {
            let mut parts = payload.split_whitespace();
            let window_id =
                parts
                    .next()
                    .ok_or_else(|| TmuxProtocolError::MalformedNotification {
                        line: line.to_string(),
                        reason: "missing window id".into(),
                    })?;
            validate_window_id(window_id)?;
            let layout = parts
                .next()
                .ok_or_else(|| TmuxProtocolError::MalformedNotification {
                    line: line.to_string(),
                    reason: "missing window layout".into(),
                })?;
            let visible_layout = parts.next().map(ToString::to_string);
            let flags = parts.next().map(ToString::to_string);
            TmuxControlEvent::LayoutChange(TmuxLayoutChange {
                window_id: window_id.to_string(),
                layout: layout.to_string(),
                visible_layout,
                flags,
            })
        }
        "%session-changed" => {
            let (session_id, session_name) = payload.split_once(' ').ok_or_else(|| {
                TmuxProtocolError::MalformedNotification {
                    line: line.to_string(),
                    reason: "missing session name".into(),
                }
            })?;
            TmuxControlEvent::SessionChanged {
                session_id: session_id.to_string(),
                session_name: session_name.to_string(),
            }
        }
        "%sessions-changed" => TmuxControlEvent::SessionsChanged,
        "%session-renamed" => TmuxControlEvent::SessionRenamed {
            session_name: payload.to_string(),
        },
        "%pause" => {
            let pane_id = first_token(payload, line, "pane id")?;
            validate_pane_id(pane_id)?;
            TmuxControlEvent::Pause {
                pane_id: pane_id.to_string(),
            }
        }
        "%continue" => {
            let pane_id = first_token(payload, line, "pane id")?;
            validate_pane_id(pane_id)?;
            TmuxControlEvent::Continue {
                pane_id: pane_id.to_string(),
            }
        }
        "%exit" => {
            let trimmed = payload.trim();
            TmuxControlEvent::Exit {
                reason: if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                },
            }
        }
        _ => TmuxControlEvent::Other {
            kind: kind.to_string(),
            payload: payload.to_string(),
        },
    };

    Ok(Some(event))
}

/// Extracts the first whitespace-delimited token from `payload`, failing with `MalformedNotification` if absent.
fn first_token<'a>(
    payload: &'a str,
    line: &str,
    label: &str,
) -> Result<&'a str, TmuxProtocolError> {
    payload
        .split_whitespace()
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: format!("missing {label}"),
        })
}

/// Parses an optional trimmed `i32` field from a `list-panes` row, mapping blank strings to `Ok(None)`.
fn parse_optional_i32(
    raw: &str,
    line: &str,
    field: &str,
) -> Result<Option<i32>, TmuxProtocolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<i32>()
        .map(Some)
        .map_err(|_| TmuxProtocolError::InvalidPaneRow {
            line: line.to_string(),
            reason: format!("invalid {field}: {raw:?}"),
        })
}

/// Returns `Some(trimmed)` when `value` contains non-whitespace text, or `None` when blank.
fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_RETAINED_LINE_BUFFER_CAPACITY, TmuxControlParser, TmuxProtocolError,
        decode_tmux_octal_bytes, decode_tmux_octal_bytes_scalar,
    };

    #[test]
    fn line_buffer_stays_unallocated_for_complete_lines_reuses_normal_capacity_and_shrinks_spikes()
    -> Result<(), TmuxProtocolError> {
        let mut parser = TmuxControlParser::new();

        let events = parser.feed(b"%output %0 hello\\012\n%output %0 world\\012\n")?;
        assert_eq!(events.len(), 2);
        assert_eq!(parser.line_buffer.capacity(), 0);

        assert!(parser.feed(b"%output %0 partial ")?.is_empty());
        let capacity_after_first_half = parser.line_buffer.capacity();
        assert!(capacity_after_first_half > 0);

        let completed = parser.feed(b"second half\\012\n")?;
        assert_eq!(completed.len(), 1);
        assert!(parser.line_buffer.is_empty());
        assert!(parser.line_buffer.capacity() >= capacity_after_first_half);

        let mut large_prefix = b"%output %0 ".to_vec();
        large_prefix.extend(std::iter::repeat_n(b'a', 256 * 1024));
        assert!(parser.feed(&large_prefix)?.is_empty());
        assert!(parser.line_buffer.capacity() > MAX_RETAINED_LINE_BUFFER_CAPACITY);

        let large_completed = parser.feed(b"tail\\012\n")?;
        assert_eq!(large_completed.len(), 1);
        assert!(parser.line_buffer.is_empty());
        assert!(parser.line_buffer.capacity() <= MAX_RETAINED_LINE_BUFFER_CAPACITY);
        Ok(())
    }

    #[test]
    fn neon_octal_decoder_matches_scalar_reference_across_all_octals_lanes_and_tails() {
        let mut all_octals = Vec::with_capacity(256 * 4);
        for byte in 0u8..=255u8 {
            all_octals.extend_from_slice(format!("\\{byte:03o}").as_bytes());
        }
        for align in 0..=64 {
            let mut input = vec![b'a'; align];
            input.extend_from_slice(&all_octals);
            input.extend_from_slice(b"end");
            assert_eq!(
                decode_tmux_octal_bytes(&input),
                decode_tmux_octal_bytes_scalar(&input),
                "parity mismatch at align={align}"
            );
        }

        let mut block = Vec::with_capacity(80);
        for lane in 0..20_u8 {
            block.extend_from_slice(format!("\\{:03o}", lane.wrapping_mul(13)).as_bytes());
        }
        for lane in 0..16_usize {
            for offset in 0..4_usize {
                for &bad_byte in &[b'/', b'4', b'8', b':', b'X', 0x00, 0xFF] {
                    let mut mutated = block.clone();
                    mutated[lane * 4 + offset] = bad_byte;
                    assert_eq!(
                        decode_tmux_octal_bytes(&mutated),
                        decode_tmux_octal_bytes_scalar(&mutated),
                        "parity mismatch at lane={lane} offset={offset} byte={bad_byte:#x}"
                    );
                }
            }
        }

        for run_len in [0usize, 1, 15, 16, 17, 31, 32, 33] {
            for tail in [
                &b""[..],
                &b"\\"[..],
                &b"\\0"[..],
                &b"\\01"[..],
                &b"\\377"[..],
            ] {
                let mut input = Vec::with_capacity(run_len * 4 + tail.len());
                for idx in 0..run_len {
                    input.extend_from_slice(format!("\\{:03o}", (idx * 7) & 0xFF).as_bytes());
                }
                input.extend_from_slice(tail);
                assert_eq!(
                    decode_tmux_octal_bytes(&input),
                    decode_tmux_octal_bytes_scalar(&input),
                    "parity mismatch for run_len={run_len} tail={tail:?}"
                );
            }
        }
    }
}
