use std::collections::BTreeSet;
use std::fmt;

use crate::error::CoreError;
use crate::terminal::TerminalSize;

/// In-band Device Control String sequence emitted when entering `tmux -CC` control mode.
const TMUX_DCS_CONTROL_ENTRY: &[u8] = b"\x1bP1000p";
/// In-band Device Control String terminator emitted when leaving `tmux -CC` control mode.
const TMUX_DCS_CONTROL_EXIT: &[u8] = b"\x1b\\";
/// Upper bound on a single control-mode line (1 MiB) so malformed streams cannot exhaust memory.
const MAX_TMUX_CONTROL_LINE_BYTES: usize = 1024 * 1024;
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
/// Base byte capacity reserved for the `send-keys -t <pane> -H` command prefix.
const SEND_KEYS_CMD_PREFIX_CAPACITY: usize = 24;
/// Formatted width of each hex byte (`" xx"`).
const HEX_BYTE_FORMAT_LEN: usize = 3;
/// Prefix used by `tmux` when wrapping raw escape sequences under `allow-passthrough`.
const TMUX_DCS_PASSTHROUGH_PREFIX: &[u8] = b"\x1bPtmux;";
/// Maximum bytes buffered while reassembling a split `\x1bPtmux;...\x1b\\` passthrough frame.
const MAX_PASSTHROUGH_BUFFER_BYTES: usize = 16 * 1024;
/// Expected number of tab-separated columns returned by `encode_list_panes()`.
const PANE_LIST_COLUMN_COUNT: usize = 11;
/// POSIX shell exit-code offset for signal-terminated processes (`128 + signal`).
const SIGNAL_EXIT_CODE_OFFSET: i32 = 128;
/// Format string used for `list-panes` and `new-window -P` so pane discovery and exit parsing stay in sync.
const TMUX_PANE_FORMAT_STRING: &str = concat!(
    "#{session_id}\t#{session_name}\t#{window_id}\t#{window_name}\t",
    "#{pane_id}\t#{pane_current_path}\t#{pane_dead}\t#{pane_dead_status}\t",
    "#{pane_dead_signal}\t#{pane_pid}\t#{pane_current_command}"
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

    /// Parses one complete newline-terminated control-mode wire line into block state or `TmuxControlEvent`s.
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
            if let Ok(line_str) = std::str::from_utf8(slice)
                && let Some((is_error, rest)) = strip_block_closer_prefix(line_str)
                && let Ok((timestamp, command_number, flags)) = parse_block_header(line_str, rest)
                && timestamp == block.timestamp
                && command_number == block.command_number
                && flags == block.flags
            {
                if let Some(finished) = self.active_block.take() {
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
            self.active_block = Some(ActiveBlock {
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
        if remaining.len() < OCTAL_ESCAPE_BYTE_LEN {
            return Err(TmuxProtocolError::InvalidOctalEscape {
                escape: String::from_utf8_lossy(remaining).into_owned(),
            });
        }
        let first_digit = octal_digit(remaining[1]);
        let second_digit = octal_digit(remaining[2]);
        let third_digit = octal_digit(remaining[3]);
        match (first_digit, second_digit, third_digit) {
            (Some(high), Some(mid), Some(low)) => {
                let value = (u16::from(high) << 6) | (u16::from(mid) << 3) | u16::from(low);
                let decoded =
                    u8::try_from(value).map_err(|_| TmuxProtocolError::InvalidOctalEscape {
                        escape: String::from_utf8_lossy(&remaining[..OCTAL_ESCAPE_BYTE_LEN])
                            .into_owned(),
                    })?;
                output.push(decoded);
                index += OCTAL_ESCAPE_BYTE_LEN;
            }
            _ => {
                return Err(TmuxProtocolError::InvalidOctalEscape {
                    escape: String::from_utf8_lossy(&remaining[..OCTAL_ESCAPE_BYTE_LEN])
                        .into_owned(),
                });
            }
        }
    }

    Ok(output)
}

/// Stateful per-pane unwrapper for `tmux` `allow-passthrough` DCS frames (`\x1bPtmux;...\x1b\\`).
///
/// Buffers incomplete frames across `%output` chunk boundaries so split OSC 7501 sequences
/// still arrive intact at the local terminal engine.
#[derive(Debug, Default, Clone)]
pub struct TmuxPassthroughUnwrapper {
    pending: Vec<u8>,
}

impl TmuxPassthroughUnwrapper {
    /// Creates an empty passthrough unwrapper.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears any partial buffered frame (called on reconnect or terminal resync).
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    /// Processes the next chunk of raw pane bytes, emitting unwrapped bytes and buffering any trailing partial frame.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.pending.is_empty() && !contains_byte(chunk, 0x1b) {
            return chunk.to_vec();
        }

        let mut combined = std::mem::take(&mut self.pending);
        combined.extend_from_slice(chunk);

        let mut output = Vec::with_capacity(combined.len());
        let mut index = 0;

        while index < combined.len() {
            let tail = &combined[index..];
            if tail.starts_with(TMUX_DCS_PASSTHROUGH_PREFIX) {
                let body_start = index + TMUX_DCS_PASSTHROUGH_PREFIX.len();
                match decode_passthrough_body(&combined, body_start) {
                    PassthroughMatch::Complete {
                        unwrapped,
                        next_index,
                    } => {
                        output.extend_from_slice(&unwrapped);
                        index = next_index;
                        continue;
                    }
                    PassthroughMatch::Incomplete => {
                        if tail.len() <= MAX_PASSTHROUGH_BUFFER_BYTES {
                            self.pending.extend_from_slice(tail);
                            break;
                        }
                        // Bounded overflow guard: flush raw bytes rather than growing unboundedly.
                        output.extend_from_slice(tail);
                        break;
                    }
                }
            }

            if is_proper_prefix_of_passthrough(tail) {
                self.pending.extend_from_slice(tail);
                break;
            }

            output.push(combined[index]);
            index += 1;
        }

        output
    }

    /// Flushes any trailing incomplete bytes on stream close.
    pub fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

/// Stateless convenience helper unwrapping complete `\x1bPtmux;...\x1b\\` wrappers from a single slice.
pub fn unwrap_tmux_passthrough_sequences(input: &[u8]) -> Vec<u8> {
    let mut unwrapper = TmuxPassthroughUnwrapper::new();
    let mut output = unwrapper.feed(input);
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

/// Encodes `kill-pane -t %<pane>` for explicitly closing a Code Buddy-spawned remote Session.
pub fn encode_kill_pane(pane_id: &str) -> Result<String, TmuxProtocolError> {
    validate_pane_id(pane_id)?;
    Ok(format!("kill-pane -t {pane_id}\n"))
}

/// Encodes `detach-client` so the local app disconnects cleanly while remote `tmux` sessions keep running.
pub fn encode_detach_client() -> String {
    "detach-client\n".to_string()
}

/// Parses a single tab-delimited pane row returned by `encode_list_panes()` or `encode_new_window()`.
pub fn parse_pane_row(line: &str) -> Result<TmuxPaneInfo, TmuxProtocolError> {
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

/// Converts an ASCII octal digit `'0'..='7'` to its numeric value `0..=7`.
fn octal_digit(byte: u8) -> Option<u8> {
    if (b'0'..=b'7').contains(&byte) {
        Some(byte - b'0')
    } else {
        None
    }
}

/// Returns `true` when `haystack` contains `target`.
fn contains_byte(haystack: &[u8], target: u8) -> bool {
    haystack.contains(&target)
}

/// Returns `true` when `tail` is a non-empty strict prefix of the `\x1bPtmux;` DCS passthrough opener.
fn is_proper_prefix_of_passthrough(tail: &[u8]) -> bool {
    !tail.is_empty()
        && tail.len() < TMUX_DCS_PASSTHROUGH_PREFIX.len()
        && TMUX_DCS_PASSTHROUGH_PREFIX.starts_with(tail)
}

/// Result of attempting to unwrap a `tmux;` DCS passthrough body from a buffered byte slice.
enum PassthroughMatch {
    /// Complete passthrough wrapper decoded through its terminating `ESC \`.
    Complete {
        /// Unwrapped inner terminal bytes with doubled `ESC` unescaped.
        unwrapped: Vec<u8>,
        /// Byte offset immediately following the closing `ESC \`.
        next_index: usize,
    },
    /// More input bytes are required before the closing `ESC \` arrives.
    Incomplete,
}

/// Unescapes a `tmux;` DCS passthrough body starting at `body_start` until its terminating `ESC \`.
fn decode_passthrough_body(input: &[u8], body_start: usize) -> PassthroughMatch {
    let mut unwrapped = Vec::new();
    let mut cursor = body_start;

    while cursor < input.len() {
        if input[cursor] == 0x1b {
            if cursor + 1 >= input.len() {
                return PassthroughMatch::Incomplete;
            }
            match input[cursor + 1] {
                // Doubled ESC inside tmux DCS passthrough represents a single inner ESC.
                0x1b => {
                    unwrapped.push(0x1b);
                    cursor += 2;
                }
                // Single ESC followed by '\' terminates the outer DCS passthrough wrapper.
                b'\\' => {
                    return PassthroughMatch::Complete {
                        unwrapped,
                        next_index: cursor + 2,
                    };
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

    PassthroughMatch::Incomplete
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

/// Parses a `%extended-output <pane_id> <age_ms> ... : <octal_payload>` notification into `TmuxControlEvent::ExtendedOutput`.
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
    let age_ms = next_header_u64(&mut fields, &format!("%extended-output {header}"), "age_ms")?;

    let encoded_payload = &rest[sep_pos + separator.len()..];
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
