use std::collections::BTreeSet;
use std::fmt;

use crate::error::CoreError;
use crate::terminal::TerminalSize;

/// In-band Device Control String sequence emitted when entering `tmux -CC` control mode.
pub const TMUX_DCS_CONTROL_ENTRY: &[u8] = b"\x1bP1000p";
/// In-band Device Control String terminator emitted when leaving `tmux -CC` control mode.
pub const TMUX_DCS_CONTROL_EXIT: &[u8] = b"\x1b\\";
/// Upper bound on a single control-mode line (1 MiB) so malformed streams cannot exhaust memory.
pub const MAX_TMUX_CONTROL_LINE_BYTES: usize = 1024 * 1024;
/// Maximum raw input bytes encoded per `send-keys -H` command so large pastes fit tmux command buffers.
pub const MAX_SEND_KEYS_HEX_CHUNK_BYTES: usize = 256;
/// Default `refresh-client -f pause-after=<secs>` threshold preventing chatty panes from stalling Ctrl-C.
pub const DEFAULT_PAUSE_AFTER_SECS: u32 = 5;
/// Bit flag on `%begin`/`%end`/`%error` indicating a command originated from the control client stdin.
const TMUX_CLIENT_COMMAND_FLAG: u64 = 1;
/// Prefix used by `tmux` when wrapping raw escape sequences under `allow-passthrough`.
const TMUX_DCS_PASSTHROUGH_PREFIX: &[u8] = b"\x1bPtmux;";
/// Expected number of tab-separated columns returned by `encode_list_panes()`.
const PANE_LIST_COLUMN_COUNT: usize = 10;
/// Format string used for `list-panes` and `new-window -P` so pane discovery and exit parsing stay in sync.
const TMUX_PANE_FORMAT_STRING: &str = concat!(
    "#{session_id}\t#{session_name}\t#{window_id}\t#{window_name}\t",
    "#{pane_id}\t#{pane_current_path}\t#{pane_dead}\t#{pane_dead_status}\t",
    "#{pane_pid}\t#{pane_current_command}"
);

/// Typed wire-protocol and command-encoding errors for `tmux` Control Mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxProtocolError {
    /// A tmux pane identifier did not match `%<digits>`.
    InvalidPaneId(String),
    /// A tmux window identifier did not match `@<digits>`.
    InvalidWindowId(String),
    /// An argument contained a control character such as NUL or newline that cannot be framed safely.
    InvalidCommandArgument { argument: String, reason: String },
    /// An octal escape inside `%output` or `%extended-output` was truncated, non-octal, or > 0o377.
    InvalidOctalEscape { escape: String },
    /// A `%...` notification line did not match the documented control-mode syntax.
    MalformedNotification { line: String, reason: String },
    /// Saw `%end`/`%error` without a matching open `%begin` block, or mismatched block header fields.
    UnexpectedBlockDelimiter { line: String },
    /// A control-mode line exceeded `MAX_TMUX_CONTROL_LINE_BYTES`.
    LineTooLong { max_bytes: usize },
    /// Terminal dimensions must be strictly positive in both columns and rows.
    InvalidTerminalSize { cols: u16, rows: u16 },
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
            Self::InvalidTerminalSize { cols, rows } => {
                write!(f, "invalid terminal size {cols}x{rows}")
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
    pub pane_pid: Option<u32>,
    pub current_command: Option<String>,
}

#[derive(Debug, Clone)]
struct ActiveBlock {
    timestamp: u64,
    command_number: u64,
    flags: u64,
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

        for &byte in chunk {
            if byte == b'\n' {
                let raw_line = std::mem::take(&mut self.line_buffer);
                self.parse_complete_line(raw_line, &mut events)?;
            } else {
                if self.line_buffer.len() >= MAX_TMUX_CONTROL_LINE_BYTES {
                    self.line_buffer.clear();
                    return Err(TmuxProtocolError::LineTooLong {
                        max_bytes: MAX_TMUX_CONTROL_LINE_BYTES,
                    });
                }
                self.line_buffer.push(byte);
            }
        }

        // Handle a bare DCS exit sequence (`\x1b\\`) with no trailing newline.
        if self.active_block.is_none() && self.line_buffer.as_slice() == TMUX_DCS_CONTROL_EXIT {
            self.line_buffer.clear();
            events.push(TmuxControlEvent::ControlModeExited);
        }

        Ok(events)
    }

    /// Flushes any trailing buffered line on stream EOF.
    pub fn finish(&mut self) -> Result<Vec<TmuxControlEvent>, TmuxProtocolError> {
        let mut events = Vec::new();
        if !self.line_buffer.is_empty() {
            let raw_line = std::mem::take(&mut self.line_buffer);
            self.parse_complete_line(raw_line, &mut events)?;
        }
        Ok(events)
    }

    fn parse_complete_line(
        &mut self,
        mut raw_line: Vec<u8>,
        events: &mut Vec<TmuxControlEvent>,
    ) -> Result<(), TmuxProtocolError> {
        if raw_line.last() == Some(&b'\r') {
            raw_line.pop();
        }

        let mut slice = raw_line.as_slice();

        if self.active_block.is_none() {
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

        if let Some(block) = self.active_block.as_mut() {
            if let Ok(line_str) = std::str::from_utf8(slice) {
                if let Some(rest) = line_str.strip_prefix("%end ")
                    && let Ok((ts, num, flags)) = parse_block_header(line_str, rest)
                    && ts == block.timestamp
                    && num == block.command_number
                    && flags == block.flags
                {
                    if let Some(finished) = self.active_block.take() {
                        events.push(TmuxControlEvent::CommandResponse(TmuxCommandBlock {
                            timestamp: finished.timestamp,
                            command_number: finished.command_number,
                            flags: finished.flags,
                            lines: finished.lines,
                            is_error: false,
                        }));
                    }
                    return Ok(());
                }
                if let Some(rest) = line_str.strip_prefix("%error ")
                    && let Ok((ts, num, flags)) = parse_block_header(line_str, rest)
                    && ts == block.timestamp
                    && num == block.command_number
                    && flags == block.flags
                {
                    if let Some(finished) = self.active_block.take() {
                        events.push(TmuxControlEvent::CommandResponse(TmuxCommandBlock {
                            timestamp: finished.timestamp,
                            command_number: finished.command_number,
                            flags: finished.flags,
                            lines: finished.lines,
                            is_error: true,
                        }));
                    }
                    return Ok(());
                }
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
            self.active_block = Some(ActiveBlock {
                timestamp,
                command_number,
                flags,
                lines: Vec::new(),
            });
            return Ok(());
        }
        if line.starts_with("%end ") || line.starts_with("%error ") {
            return Err(TmuxProtocolError::UnexpectedBlockDelimiter {
                line: line.into_owned(),
            });
        }

        if let Some(event) = parse_text_notification(&line)? {
            events.push(event);
        }
        Ok(())
    }
}

/// Decodes tmux control-mode octal escapes (`\ooo`) into raw terminal bytes.
///
/// Preserves raw UTF-8 and ANSI/OSC bytes intact while rejecting malformed or out-of-range escapes.
pub fn decode_tmux_octal_bytes(input: &[u8]) -> Result<Vec<u8>, TmuxProtocolError> {
    let mut output = Vec::with_capacity(input.len());
    let mut index = 0;

    while index < input.len() {
        let byte = input[index];
        if byte != b'\\' {
            output.push(byte);
            index += 1;
            continue;
        }

        let remaining = &input[index..];
        if remaining.len() < 4 {
            return Err(TmuxProtocolError::InvalidOctalEscape {
                escape: String::from_utf8_lossy(remaining).into_owned(),
            });
        }
        let d0 = octal_digit(remaining[1]);
        let d1 = octal_digit(remaining[2]);
        let d2 = octal_digit(remaining[3]);
        match (d0, d1, d2) {
            (Some(a), Some(b), Some(c)) => {
                let value = (u16::from(a) << 6) | (u16::from(b) << 3) | u16::from(c);
                let decoded =
                    u8::try_from(value).map_err(|_| TmuxProtocolError::InvalidOctalEscape {
                        escape: String::from_utf8_lossy(&remaining[..4]).into_owned(),
                    })?;
                output.push(decoded);
                index += 4;
            }
            _ => {
                return Err(TmuxProtocolError::InvalidOctalEscape {
                    escape: String::from_utf8_lossy(&remaining[..4]).into_owned(),
                });
            }
        }
    }

    Ok(output)
}

/// Unwraps `tmux` `allow-passthrough` DCS wrappers (`\x1bPtmux;...\x1b\\`) so nested OSC 7501
/// and other terminal sequences reach the local VT engine cleanly.
///
/// Raw sequences not wrapped in `\x1bPtmux;` pass through unchanged.
pub fn unwrap_tmux_passthrough_sequences(input: &[u8]) -> Vec<u8> {
    if !contains_subslice(input, TMUX_DCS_PASSTHROUGH_PREFIX) {
        return input.to_vec();
    }

    let mut output = Vec::with_capacity(input.len());
    let mut index = 0;

    while index < input.len() {
        if input[index..].starts_with(TMUX_DCS_PASSTHROUGH_PREFIX) {
            let body_start = index + TMUX_DCS_PASSTHROUGH_PREFIX.len();
            if let Some((unwrapped, next_index)) = decode_passthrough_body(input, body_start) {
                output.extend_from_slice(&unwrapped);
                index = next_index;
                continue;
            }
        }
        output.push(input[index]);
        index += 1;
    }

    output
}

/// Encodes a `refresh-client -C` command for global or per-window (`@<id>:WxH`) viewport sizing.
pub fn encode_refresh_client_size(
    window_id: Option<&str>,
    size: TerminalSize,
) -> Result<String, TmuxProtocolError> {
    let cols = size.cols();
    let rows = size.rows();
    if cols == 0 || rows == 0 {
        return Err(TmuxProtocolError::InvalidTerminalSize { cols, rows });
    }
    match window_id {
        Some(win_id) => {
            validate_window_id(win_id)?;
            Ok(format!("refresh-client -C {win_id}:{cols}x{rows}\n"))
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
        let mut command = String::with_capacity(24 + pane_id.len() + chunk.len() * 3);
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

/// Encodes `list-panes -a -F ...` covering session, window, pane, working directory, and `pane_dead_status`.
pub fn encode_list_panes() -> String {
    format!("list-panes -a -F \"{TMUX_PANE_FORMAT_STRING}\"\n")
}

/// Encodes `new-window -P -F ...` to spawn a remote window and atomically return its `TmuxPaneInfo` row.
pub fn encode_new_window(
    title: Option<&str>,
    working_directory: Option<&str>,
    program: Option<&str>,
    args: &[String],
) -> Result<String, TmuxProtocolError> {
    let mut command = format!("new-window -P -F \"{TMUX_PANE_FORMAT_STRING}\"");

    if let Some(window_title) = title {
        let trimmed = window_title.trim();
        if !trimmed.is_empty() {
            validate_no_control_chars(trimmed)?;
            command.push_str(" -n ");
            command.push_str(&quote_tmux_arg(trimmed));
        }
    }

    if let Some(dir) = working_directory {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            validate_no_control_chars(trimmed)?;
            command.push_str(" -c ");
            command.push_str(&quote_tmux_arg(trimmed));
        }
    }

    if let Some(executable) = program {
        let trimmed = executable.trim();
        if !trimmed.is_empty() {
            validate_no_control_chars(trimmed)?;
            command.push(' ');
            command.push_str(&quote_tmux_arg(trimmed));
            for arg in args {
                validate_no_control_chars(arg)?;
                command.push(' ');
                command.push_str(&quote_tmux_arg(arg));
            }
        }
    }

    command.push('\n');
    Ok(command)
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

/// Encodes `kill-pane -t %<pane>` for explicitly closing a remote Session.
pub fn encode_kill_pane(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!("kill-pane -t {pane_id}\n"))
}

/// Encodes `detach-client` so the local app disconnects cleanly while remote `tmux` sessions keep running.
pub fn encode_detach_client() -> String {
    "detach-client\n".to_string()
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
pub fn quote_tmux_arg(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Tracks paused remote panes under `pause-after` flow control and emits recovery commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxFlowController {
    pause_after_secs: u32,
    paused_panes: BTreeSet<String>,
}

impl TmuxFlowController {
    /// Creates a new flow-control tracker configured with `pause_after_secs`.
    pub fn new(pause_after_secs: u32) -> Self {
        Self {
            pause_after_secs,
            paused_panes: BTreeSet::new(),
        }
    }

    /// Returns the configured `pause-after` threshold in seconds.
    pub const fn pause_after_secs(&self) -> u32 {
        self.pause_after_secs
    }

    /// Returns `true` when `pane_id` is currently paused awaiting snapshot recovery.
    pub fn is_paused(&self, pane_id: &str) -> bool {
        self.paused_panes.contains(pane_id)
    }

    /// Records `%pause %<pane_id>` and returns recovery commands (`capture-pane` + `continue`).
    ///
    /// Returns an empty vector if recovery is already in flight for `pane_id`.
    pub fn on_pause(&mut self, pane_id: &str) -> Result<Vec<String>, TmuxProtocolError> {
        validate_pane_id(pane_id)?;
        if !self.paused_panes.insert(pane_id.to_string()) {
            return Ok(Vec::new());
        }
        Ok(vec![
            encode_capture_pane(pane_id)?,
            encode_continue_pane(pane_id)?,
        ])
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

fn validate_pane_id(pane_id: &str) -> Result<(), TmuxProtocolError> {
    let Some(digits) = pane_id.strip_prefix('%') else {
        return Err(TmuxProtocolError::InvalidPaneId(pane_id.to_string()));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TmuxProtocolError::InvalidPaneId(pane_id.to_string()));
    }
    Ok(())
}

fn validate_window_id(window_id: &str) -> Result<(), TmuxProtocolError> {
    let Some(digits) = window_id.strip_prefix('@') else {
        return Err(TmuxProtocolError::InvalidWindowId(window_id.to_string()));
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TmuxProtocolError::InvalidWindowId(window_id.to_string()));
    }
    Ok(())
}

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

fn octal_digit(byte: u8) -> Option<u8> {
    if (b'0'..=b'7').contains(&byte) {
        Some(byte - b'0')
    } else {
        None
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn decode_passthrough_body(input: &[u8], body_start: usize) -> Option<(Vec<u8>, usize)> {
    let mut unwrapped = Vec::new();
    let mut cursor = body_start;

    while cursor < input.len() {
        if input[cursor] == 0x1b {
            if cursor + 1 >= input.len() {
                return None;
            }
            match input[cursor + 1] {
                // Doubled ESC inside tmux DCS passthrough represents a single inner ESC.
                0x1b => {
                    unwrapped.push(0x1b);
                    cursor += 2;
                }
                // Single ESC followed by '\' terminates the outer DCS passthrough wrapper.
                b'\\' => {
                    return Some((unwrapped, cursor + 2));
                }
                other => {
                    unwrapped.push(0x1b);
                    unwrapped.push(other);
                    cursor += 2;
                }
            }
        } else {
            unwrapped.push(input[cursor]);
            cursor += 1;
        }
    }

    None
}

fn parse_block_header(line: &str, rest: &str) -> Result<(u64, u64, u64), TmuxProtocolError> {
    let mut parts = rest.split_whitespace();
    let timestamp = parts
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "missing block timestamp".into(),
        })?
        .parse::<u64>()
        .map_err(|_| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "invalid block timestamp".into(),
        })?;
    let command_number = parts
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "missing command number".into(),
        })?
        .parse::<u64>()
        .map_err(|_| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "invalid command number".into(),
        })?;
    let flags = parts
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "missing block flags".into(),
        })?
        .parse::<u64>()
        .map_err(|_| TmuxProtocolError::MalformedNotification {
            line: line.to_string(),
            reason: "invalid block flags".into(),
        })?;
    Ok((timestamp, command_number, flags))
}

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

fn parse_extended_output_notification(rest: &[u8]) -> Result<TmuxControlEvent, TmuxProtocolError> {
    let separator = b" : ";
    let sep_pos = rest
        .windows(separator.len())
        .position(|window| window == separator)
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {}", String::from_utf8_lossy(rest)),
            reason: "missing ' : ' payload separator".into(),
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
    let age_ms = fields
        .next()
        .ok_or_else(|| TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {header}"),
            reason: "missing age_ms".into(),
        })?
        .parse::<u64>()
        .map_err(|_| TmuxProtocolError::MalformedNotification {
            line: format!("%extended-output {header}"),
            reason: "invalid age_ms".into(),
        })?;

    let encoded_payload = &rest[sep_pos + separator.len()..];
    let bytes = decode_tmux_octal_bytes(encoded_payload)?;
    Ok(TmuxControlEvent::ExtendedOutput {
        pane_id: pane_id.to_string(),
        age_ms,
        bytes,
    })
}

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
            validate_window_id(payload)?;
            TmuxControlEvent::WindowAdd {
                window_id: payload.to_string(),
            }
        }
        "%window-close" => {
            validate_window_id(payload)?;
            TmuxControlEvent::WindowClose {
                window_id: payload.to_string(),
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
            validate_pane_id(payload)?;
            TmuxControlEvent::Pause {
                pane_id: payload.to_string(),
            }
        }
        "%continue" => {
            validate_pane_id(payload)?;
            TmuxControlEvent::Continue {
                pane_id: payload.to_string(),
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

fn parse_pane_row(line: &str) -> Result<TmuxPaneInfo, TmuxProtocolError> {
    let columns: Vec<&str> = line.split('\t').collect();
    if columns.len() != PANE_LIST_COLUMN_COUNT {
        return Err(TmuxProtocolError::InvalidPaneRow {
            line: line.to_string(),
            reason: format!(
                "expected {PANE_LIST_COLUMN_COUNT} tab-separated columns, found {}",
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

    let dead_status =
        if columns[7].trim().is_empty() {
            None
        } else {
            let code = columns[7].trim().parse::<i32>().map_err(|_| {
                TmuxProtocolError::InvalidPaneRow {
                    line: line.to_string(),
                    reason: format!("invalid pane_dead_status: {:?}", columns[7]),
                }
            })?;
            Some(code)
        };

    let pane_pid =
        if columns[8].trim().is_empty() {
            None
        } else {
            let pid = columns[8].trim().parse::<u32>().map_err(|_| {
                TmuxProtocolError::InvalidPaneRow {
                    line: line.to_string(),
                    reason: format!("invalid pane_pid: {:?}", columns[8]),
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
        pane_pid,
        current_command: non_empty_string(columns[9]),
    })
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
