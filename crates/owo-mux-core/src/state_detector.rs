use crate::domain::{SessionStatus, SessionTelemetry};
use crate::session_backend::SessionProcessLiveness;
use crate::simd;
use crate::terminal::{
    ProgramStatusEvent, ProgramStatusState, ShellIntegrationEvent, TerminalEvent,
    TerminalProgressState,
};

/// Capability response written back to the PTY when an agent probes OSC 7501 (`ESC ] 7501 ; ? ST`).
pub const OSC_7501_CAPABILITY_RESPONSE: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
/// DECSET 1004 sequence sent to a PTY when its Session gains keyboard and window focus.
pub const FOCUS_IN_SEQUENCE: &[u8] = b"\x1b[I";
/// DECSET 1004 sequence sent to a PTY when its Session loses focus (pane switch or window blur).
pub const FOCUS_OUT_SEQUENCE: &[u8] = b"\x1b[O";
/// Sustained PTY output silence before Layer 3 falls back from `Running` to `Stopped` (45 s covers normal LLM thinking pauses, tool waits, and silent builds).
pub const SILENCE_DEBOUNCE_MS: u64 = 45_000;
/// Grace window after pressing Enter so silent LLM thinking stays `Running` before the first token (60 s exceeds `SILENCE_DEBOUNCE_MS`).
pub const POST_ENTER_GRACE_MS: u64 = 60_000;
/// Fast settle window for a calm `IdlePrompt` with zero active work or subagents (2 s avoids 45 s lag while tolerating brief redraw gaps).
pub const IDLE_PROMPT_SETTLE_MS: u64 = 2_000;
/// Short post-Enter grace window for `IdlePrompt` / `ErrorPrompt` viewports so submitting a prompt stays `Running` while the agent starts thinking.
pub const IDLE_PROMPT_ENTER_GRACE_MS: u64 = 8_000;
/// Rolling time window used to classify PTY output bursts as active work.
pub const OUTPUT_ACTIVITY_WINDOW_MS: u64 = 1_000;
/// Minimum output bytes inside `OUTPUT_ACTIVITY_WINDOW_MS` to mark a Session as actively working.
pub const OUTPUT_BURST_THRESHOLD_BYTES: usize = 16;
/// Redraw-suppression window in milliseconds after focus or resize/redraw transitions so DECSET 1004 / SIGWINCH repaints on idle Sessions never masquerade as active work (`PROG-051`).
pub const FOCUS_REDRAW_SUPPRESSION_MS: u64 = 1_500;
/// Maximum byte length accepted for a discovered OSC 8 hyperlink URI (4 KiB covers long signed URLs while bounding untrusted payloads).
pub const MAX_OSC8_HYPERLINK_BYTES: usize = 4_096;

/// Maximum bytes buffered for a single OSC or DCS control sequence before discarding it safely.
const MAX_CONTROL_SEQUENCE_BYTES: usize = 8_192;
/// Maximum valid percentage for OSC 7501 and OSC 9;4 progress indicators.
const MAX_PROGRESS_PERCENT: u8 = 100;
/// Maximum valid percentage for OSC 7501 `ctx=<0..=100>` context window usage reports.
const MAX_CONTEXT_PERCENT: u8 = 100;
/// ASCII Escape byte (`ESC`).
const ASCII_ESC: u8 = 0x1B;
/// Exclusive upper bound of ASCII C0 control characters (`0x00..0x20`).
const ASCII_CONTROL_LIMIT: u8 = 0x20;
/// ASCII Bell byte (`BEL`), used both as standalone bell and as an OSC terminator.
const ASCII_BEL: u8 = 0x07;
/// ASCII Cancel byte (`CAN`), which aborts an in-progress control sequence per ECMA-48.
const ASCII_CAN: u8 = 0x18;
/// ASCII Substitute byte (`SUB`), which aborts an in-progress control sequence per ECMA-48.
const ASCII_SUB: u8 = 0x1A;
/// Prefix used by `tmux` DCS passthrough sequences (`ESC P tmux ; ... ESC \`).
const TMUX_DCS_PREFIX: &[u8] = b"tmux;";
/// Maximum nesting depth when unwrapping `tmux` DCS passthrough payloads.
const MAX_DCS_UNWRAP_DEPTH: u8 = 2;
/// Base64 sextet offset for lowercase ASCII letters (`a`..=`z`).
const BASE64_LOWERCASE_OFFSET: u8 = 26;
/// Base64 sextet offset for ASCII digits (`0`..=`9`).
const BASE64_DIGIT_OFFSET: u8 = 52;
/// Base64 sextet value for `+` and URL-safe `-`.
const BASE64_PLUS_VALUE: u8 = 62;
/// Base64 sextet value for `/` and URL-safe `_`.
const BASE64_SLASH_VALUE: u8 = 63;
/// Unicode braille spinner frames rendered by coding-agent TUIs while actively working.
const BRAILLE_SPINNER_CHARS: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Claude Code spinner frames leading its live `Verb… (Ns · …)` status row; `*` replaces `✳`/`✽` on Linux and Ghostty.
const CLAUDE_SPINNER_GLYPHS: [char; 7] = ['·', '✢', '✳', '✶', '✻', '✽', '*'];
/// Delimiters separating TUI statusline segments inside bottom viewport rows (`PROG-051`).
const STATUS_SEGMENT_DELIMITERS: [char; 3] = ['│', '·', '•'];
/// Leading active-status symbols stripped before matching `thinking…` / `working…` prefixes (`PROG-051`).
const ACTIVE_STATUS_LEADING_SYMBOLS: [char; 18] = [
    '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '·', '•', '✳', '✽', '✶', '✢', '✻', '●',
];
/// Case-insensitive interrupt hints rendered by coding-agent TUIs while an active turn is executing.
const ACTIVE_INTERRUPT_HINTS: &[&str] = &[
    "esc to interrupt",
    "ctrl+c to interrupt",
    "ctrl-c to interrupt",
    "ctrl+c to stop",
    "ctrl-c to stop",
    "ctrl+c to cancel",
    "ctrl-c to cancel",
];
/// Case-insensitive active status verbs rendered on live coding-agent progress rows (`PROG-051`).
const ACTIVE_WORK_STATUS_VERBS: &[&str] = &[
    "reading file",
    "running command",
    "writing file",
    "editing file",
];
/// Ambiguous cancel hint treated as active work only when no interactive prompt cue appears in the tail rows (`PROG-051`).
const ESC_TO_CANCEL_HINT: &str = "esc to cancel";
/// Case-insensitive confirmation/selection/navigation cues distinguishing interactive dialogs from active work (`PROG-051`).
const INTERACTIVE_PROMPT_CUES: &[&str] = &[
    "enter to confirm",
    "enter to select",
    "enter to submit",
    "enter to approve",
    "tab to amend",
    "tab amend",
    "to navigate",
    "↑/↓ navigate",
    "↑↓ navigate",
    "do you want to ",
    "yes, run command",
    "allow once",
    "allow always",
    "always allow",
    "allow for this session",
    "approve once",
    "approve always",
    "approve command",
    "approve edit",
    "y to approve",
    "[a]pprove",
    "yes, and don't ask again",
    "(y/n)",
    "[y/n]",
    "[y/n/a]",
    "(yes/no)",
    "yes/no",
];
/// Prompt glyphs marking bare coding-agent input boxes (`>` / `›` / `❯` / `✨`) (`PROG-051`).
const BARE_TUI_PROMPT_GLYPHS: [&str; 4] = [">", "›", "❯", "✨"];
/// Numbered/selected approval choice prefixes distinguishing live option menus from prose (`PROG-051`).
const INTERACTIVE_MENU_OPTION_PREFIXES: &[&str] = &[
    "> 1. yes",
    "❯ 1. yes",
    "› 1. yes",
    "> 1. approve",
    "❯ 1. approve",
    "› 1. approve",
];
/// Maximum non-empty content lines scanned upward from a bare TUI prompt when detecting an explicit error block (`PROG-051`).
const MAX_ERROR_BLOCK_SCAN_LINES: usize = 6;
/// Leading glyphs indicating a fresh non-error assistant turn that stops upward error-block scanning (`PROG-051`).
const NON_ERROR_TURN_PREFIX_GLYPHS: [char; 6] = ['●', '•', '✓', '✔', '✦', '◆'];
/// Explicit lowercased continuation prefixes belonging to a TUI error banner block (`PROG-051`).
const ERROR_BLOCK_CONTINUATION_PREFIXES: &[&str] = &[
    "full logs at:",
    "logs at:",
    "see logs:",
    "error id:",
    "request id:",
    "trace id:",
    "correlation id:",
    "caused by:",
];
/// Lowercased error keywords qualifying a `⚠`-prefixed TUI banner as an explicit `ErrorPrompt` (`PROG-051`).
const WARNING_BANNER_ERROR_KEYWORDS: &[&str] = &[
    "error",
    "quota reached",
    "quota exceeded",
    "rate limit",
    "failed",
    "timed out",
    "timeout",
];
/// Cross glyphs introducing explicit TUI error banners (`PROG-051`).
const CROSS_ERROR_GLYPHS: [char; 5] = ['✕', '✗', '✘', '✖', '❌'];
/// Lowercased prefixes qualifying a cross-glyph (`✕` / `✗` / `❌`) banner as an explicit `ErrorPrompt` (`PROG-051`).
const CROSS_BANNER_ERROR_PREFIXES: &[&str] = &[
    "error:",
    "error ",
    "api error",
    "fatal error",
    "statusline error",
    "request failed",
    "command failed",
    "connection failed",
    "authentication failed",
];
/// Lowercased quota/rate-limit substrings qualifying a cross-glyph banner as an explicit `ErrorPrompt` (`PROG-051`).
const CROSS_BANNER_ERROR_CONTAINS: &[&str] = &["quota reached", "quota exceeded", "rate limit"];
/// Explicit un-glyphed lowercased prefixes starting a TUI error banner line (`PROG-051`).
const EXPLICIT_ERROR_LINE_PREFIXES: &[&str] = &[
    "error id:",
    "fatal error:",
    "api error:",
    "statusline error:",
    "command failed: exit status",
    "rate limit exceeded",
    "rate limit error",
    "individual quota reached",
];
/// Exact lowercased un-glyphed headings matching a standalone TUI error banner line (`PROG-051`).
const EXPLICIT_ERROR_LINE_EXACT: &[&str] = &["fatal error", "api error", "statusline error"];

/// 4-way (+ `Unknown`) activity classification derived from bottom visible terminal rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportActivity {
    /// Active coding-agent execution (`● Agent(...)` tray rows, braille spinner, interrupt hints, or active status verbs).
    ActiveWork,
    /// Explicit interactive permission/choice UI or an unanswered question directly above a bare input prompt.
    InteractivePrompt,
    /// Explicit TUI error banner (statusline, quota, API, or fatal error block) directly above a bare input prompt.
    ErrorPrompt,
    /// Calm bare input box (`>` / `›` / `❯` or shell prompt) with zero active work and no interactive or error prompt.
    IdlePrompt,
    /// Tail rows do not match a recognizable active work, interactive prompt, error prompt, or idle prompt pattern.
    #[default]
    Unknown,
}

/// Byte-level state machine for `OscSignalScanner` across chunk boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ScannerState {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
    Dcs,
    DcsEscape,
    IgnoredOsc,
    IgnoredOscEscape,
    IgnoredDcs,
    IgnoredDcsEscape,
}

/// Chunk-safe, stream-ordered parser for BEL, OSC 8, OSC 7501, OSC 133, OSC 9 / 9;4 / 777, and `tmux` DCS passthrough.
///
/// Running one shared scanner across both `GhosttyTerminalBackend` and `SimTerminalBackend`
/// guarantees identical byte-order event delivery in production and sim tests.
#[derive(Debug, Clone, Default)]
pub struct OscSignalScanner {
    state: ScannerState,
    buffer: Vec<u8>,
}

impl OscSignalScanner {
    /// Creates a new streaming signal scanner starting in ground state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw PTY output bytes across arbitrary chunk boundaries and appends decoded events in stream order.
    pub fn feed(&mut self, bytes: &[u8], out_events: &mut Vec<TerminalEvent>) {
        self.feed_with_depth(bytes, out_events, 0);
    }

    /// Feeds bytes while capping nested `tmux` DCS passthrough recursion at `depth`.
    fn feed_with_depth(&mut self, bytes: &[u8], out_events: &mut Vec<TerminalEvent>, depth: u8) {
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            match self.state {
                ScannerState::Ground => {
                    let Some(match_offset) =
                        simd::find_any_of_2(&bytes[cursor..], ASCII_ESC, ASCII_BEL)
                    else {
                        break;
                    };
                    cursor += match_offset;
                    if bytes[cursor] == ASCII_ESC {
                        self.state = ScannerState::Escape;
                    } else {
                        out_events.push(TerminalEvent::Bell);
                    }
                    cursor += 1;
                }
                ScannerState::Osc | ScannerState::Dcs => {
                    let ignored_state = if self.state == ScannerState::Osc {
                        ScannerState::IgnoredOsc
                    } else {
                        ScannerState::IgnoredDcs
                    };
                    let remaining = &bytes[cursor..];
                    match simd::find_lt_u8(remaining, ASCII_CONTROL_LIMIT) {
                        Some(match_offset) => {
                            self.append_control_bytes(&remaining[..match_offset], ignored_state);
                            cursor += match_offset;
                            self.step_byte(bytes[cursor], out_events, depth);
                            cursor += 1;
                        }
                        None => {
                            self.append_control_bytes(remaining, ignored_state);
                            break;
                        }
                    }
                }
                ScannerState::IgnoredOsc | ScannerState::IgnoredDcs => {
                    let Some(match_offset) =
                        simd::find_lt_u8(&bytes[cursor..], ASCII_CONTROL_LIMIT)
                    else {
                        break;
                    };
                    cursor += match_offset;
                    self.step_byte(bytes[cursor], out_events, depth);
                    cursor += 1;
                }
                ScannerState::Escape
                | ScannerState::OscEscape
                | ScannerState::DcsEscape
                | ScannerState::IgnoredOscEscape
                | ScannerState::IgnoredDcsEscape => {
                    self.step_byte(bytes[cursor], out_events, depth);
                    cursor += 1;
                }
            }
        }
    }

    /// Appends plain control payload bytes to `self.buffer` or switches to `ignored_state` on cap overflow.
    fn append_control_bytes(&mut self, slice: &[u8], ignored_state: ScannerState) {
        let Some(remaining_cap) = MAX_CONTROL_SEQUENCE_BYTES.checked_sub(self.buffer.len()) else {
            self.buffer.clear();
            self.state = ignored_state;
            return;
        };
        if slice.len() <= remaining_cap {
            self.buffer.extend_from_slice(slice);
        } else {
            self.buffer.clear();
            self.state = ignored_state;
        }
    }

    /// Transitions from an `ESC` byte into OSC, DCS, another `ESC`, or `fallback_state`.
    fn enter_escape_dispatch(&mut self, byte: u8, fallback_state: ScannerState) {
        match byte {
            b']' => {
                self.buffer.clear();
                self.state = ScannerState::Osc;
            }
            b'P' => {
                self.buffer.clear();
                self.state = ScannerState::Dcs;
            }
            ASCII_ESC => {
                self.buffer.clear();
                self.state = ScannerState::Escape;
            }
            _ => {
                self.buffer.clear();
                self.state = fallback_state;
            }
        }
    }

    /// Advances the OSC/DCS scanner by one byte and pushes completed `TerminalEvent`s to `out_events`.
    fn step_byte(&mut self, byte: u8, out_events: &mut Vec<TerminalEvent>, depth: u8) {
        match self.state {
            ScannerState::Ground => match byte {
                ASCII_ESC => self.state = ScannerState::Escape,
                ASCII_BEL => out_events.push(TerminalEvent::Bell),
                _ => {}
            },
            ScannerState::Escape => {
                self.enter_escape_dispatch(byte, ScannerState::Ground);
            }
            ScannerState::Osc => match byte {
                ASCII_BEL => {
                    self.dispatch_osc(out_events);
                    self.buffer.clear();
                    self.state = ScannerState::Ground;
                }
                ASCII_ESC => {
                    self.state = ScannerState::OscEscape;
                }
                // Abort malformed or unterminated OSC payloads on ECMA-48 cancel or line breaks.
                ASCII_CAN | ASCII_SUB | b'\r' | b'\n' => {
                    self.buffer.clear();
                    self.state = ScannerState::Ground;
                }
                _ => {
                    if self.buffer.len() < MAX_CONTROL_SEQUENCE_BYTES {
                        self.buffer.push(byte);
                    } else {
                        self.buffer.clear();
                        self.state = ScannerState::IgnoredOsc;
                    }
                }
            },
            ScannerState::OscEscape => {
                if byte == b'\\' {
                    self.dispatch_osc(out_events);
                    self.buffer.clear();
                    self.state = ScannerState::Ground;
                } else {
                    self.enter_escape_dispatch(byte, ScannerState::Ground);
                }
            }
            ScannerState::Dcs => match byte {
                ASCII_ESC => {
                    self.state = ScannerState::DcsEscape;
                }
                ASCII_CAN | ASCII_SUB => {
                    self.buffer.clear();
                    self.state = ScannerState::Ground;
                }
                _ => {
                    if self.buffer.len() < MAX_CONTROL_SEQUENCE_BYTES {
                        self.buffer.push(byte);
                    } else {
                        self.buffer.clear();
                        self.state = ScannerState::IgnoredDcs;
                    }
                }
            },
            ScannerState::DcsEscape => match byte {
                b'\\' => {
                    self.dispatch_dcs(out_events, depth);
                    self.buffer.clear();
                    self.state = ScannerState::Ground;
                }
                ASCII_ESC => {
                    // Doubled ESC inside `tmux;` DCS passthrough represents a literal ESC byte.
                    if self.buffer.len() + 2 <= MAX_CONTROL_SEQUENCE_BYTES {
                        self.buffer.push(ASCII_ESC);
                        self.buffer.push(ASCII_ESC);
                        self.state = ScannerState::Dcs;
                    } else {
                        self.buffer.clear();
                        self.state = ScannerState::IgnoredDcs;
                    }
                }
                _ => {
                    self.enter_escape_dispatch(byte, ScannerState::Ground);
                }
            },
            ScannerState::IgnoredOsc => match byte {
                ASCII_BEL | ASCII_CAN | ASCII_SUB | b'\r' | b'\n' => {
                    self.state = ScannerState::Ground;
                }
                ASCII_ESC => {
                    self.state = ScannerState::IgnoredOscEscape;
                }
                _ => {}
            },
            ScannerState::IgnoredOscEscape => match byte {
                b'\\' => self.state = ScannerState::Ground,
                ASCII_ESC => self.state = ScannerState::IgnoredOscEscape,
                _ => self.enter_escape_dispatch(byte, ScannerState::IgnoredOsc),
            },
            ScannerState::IgnoredDcs => match byte {
                ASCII_CAN | ASCII_SUB => {
                    self.state = ScannerState::Ground;
                }
                ASCII_ESC => {
                    self.state = ScannerState::IgnoredDcsEscape;
                }
                _ => {}
            },
            ScannerState::IgnoredDcsEscape => match byte {
                b'\\' => self.state = ScannerState::Ground,
                ASCII_ESC => self.state = ScannerState::IgnoredDcsEscape,
                _ => self.enter_escape_dispatch(byte, ScannerState::IgnoredDcs),
            },
        }
    }

    /// Parses the buffered OSC payload and appends matching `TerminalEvent`s to `out_events`.
    fn dispatch_osc(&self, out_events: &mut Vec<TerminalEvent>) {
        let Ok(body) = std::str::from_utf8(&self.buffer) else {
            return;
        };
        let Some((code, payload)) = body.split_once(';') else {
            return;
        };

        match code {
            "7501" => {
                parse_osc_7501(payload, out_events);
            }
            "133" => {
                if let Some(event) = parse_osc_133(payload) {
                    out_events.push(TerminalEvent::ShellIntegration(event));
                }
            }
            "9" => {
                if let Some(event) = parse_osc_9(payload) {
                    out_events.push(event);
                }
            }
            "777" => {
                if let Some(event) = parse_osc_777(payload) {
                    out_events.push(event);
                }
            }
            "8" => {
                if let Some(uri) = parse_osc_8_hyperlink(payload) {
                    out_events.push(TerminalEvent::HyperlinkDiscovered(uri));
                }
            }
            _ => {}
        }
    }

    /// Unwraps `tmux;` DCS passthrough payloads and recursively scans inner bytes up to `MAX_DCS_UNWRAP_DEPTH`.
    fn dispatch_dcs(&self, out_events: &mut Vec<TerminalEvent>, depth: u8) {
        if depth >= MAX_DCS_UNWRAP_DEPTH {
            return;
        }
        let Some(escaped_inner) = self.buffer.strip_prefix(TMUX_DCS_PREFIX) else {
            return;
        };

        let mut unwrapped = Vec::with_capacity(escaped_inner.len());
        let mut index = 0;
        while index < escaped_inner.len() {
            let Some(rel_esc) = simd::find_byte(&escaped_inner[index..], ASCII_ESC) else {
                unwrapped.extend_from_slice(&escaped_inner[index..]);
                break;
            };
            let esc_pos = index + rel_esc;
            unwrapped.extend_from_slice(&escaped_inner[index..esc_pos]);
            unwrapped.push(ASCII_ESC);
            if escaped_inner.get(esc_pos + 1) == Some(&ASCII_ESC) {
                index = esc_pos + 2;
            } else {
                index = esc_pos + 1;
            }
        }

        let mut inner_scanner = Self::new();
        inner_scanner.feed_with_depth(&unwrapped, out_events, depth + 1);
    }
}

/// Parses an OSC 7501 payload (`?` capability query or `key=value[:key=value]...` status and telemetry update).
fn parse_osc_7501(payload: &str, out_events: &mut Vec<TerminalEvent>) {
    let trimmed = payload.trim();
    if trimmed == "?" {
        out_events.push(TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec(),
        ));
        return;
    }

    let mut state: Option<ProgramStatusState> = None;
    let mut kind: Option<String> = None;
    let mut progress: Option<u8> = None;
    let mut message: Option<String> = None;
    let mut context_used_percent: Option<u8> = None;
    let mut active_subagents: Option<u16> = None;

    for pair in trimmed.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "state" => {
                state = match value {
                    "idle" => Some(ProgramStatusState::Idle),
                    "working" => Some(ProgramStatusState::Working),
                    "done" => Some(ProgramStatusState::Done),
                    "blocked" => Some(ProgramStatusState::Blocked),
                    "error" => Some(ProgramStatusState::Error),
                    "clear" => Some(ProgramStatusState::Clear),
                    _ => None,
                };
            }
            "kind" if !value.trim().is_empty() => {
                kind = Some(value.trim().to_string());
            }
            "progress" => {
                if let Ok(parsed) = value.parse::<u8>()
                    && parsed <= MAX_PROGRESS_PERCENT
                {
                    progress = Some(parsed);
                }
            }
            "msg" if !value.is_empty() => {
                message = decode_osc_7501_message(value);
            }
            "ctx" => {
                if !value.is_empty()
                    && value.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(parsed) = value.parse::<u8>()
                    && parsed <= MAX_CONTEXT_PERCENT
                {
                    context_used_percent = Some(parsed);
                }
            }
            "subagents" => {
                if !value.is_empty()
                    && value.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(parsed) = value.parse::<u16>()
                {
                    active_subagents = Some(parsed);
                }
            }
            _ => {}
        }
    }

    if let Some(state) = state {
        out_events.push(TerminalEvent::ProgramStatus(ProgramStatusEvent {
            state,
            kind,
            progress,
            message,
        }));
    }
    if context_used_percent.is_some() || active_subagents.is_some() {
        out_events.push(TerminalEvent::SessionTelemetry(SessionTelemetry {
            context_used_percent,
            active_subagents,
            ..SessionTelemetry::default()
        }));
    }
}

/// Decodes an OSC 7501 `msg=<b64>` field, falling back to plain text if decoded bytes contain control chars.
fn decode_osc_7501_message(raw: &str) -> Option<String> {
    if let Some(decoded_bytes) = decode_base64(raw)
        && let Ok(text) = String::from_utf8(decoded_bytes)
        && !text
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Hand-rolled standard/URL-safe base64 decoder avoiding an extra crate dependency (PROG-027).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CONTROL_SEQUENCE_BYTES || bytes.len() % 4 == 1 {
        return None;
    }

    let capacity = (bytes.len() / 4).checked_mul(3)?.checked_add(3)?;
    let mut output = Vec::with_capacity(capacity);
    let mut quartet = [0u8; 4];
    let mut count = 0usize;
    let mut saw_padding = false;

    for &byte in bytes {
        if byte == b'=' {
            saw_padding = true;
            continue;
        }
        if saw_padding {
            return None;
        }
        let sextet = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + BASE64_LOWERCASE_OFFSET,
            b'0'..=b'9' => byte - b'0' + BASE64_DIGIT_OFFSET,
            b'+' | b'-' => BASE64_PLUS_VALUE,
            b'/' | b'_' => BASE64_SLASH_VALUE,
            _ => return None,
        };
        quartet[count] = sextet;
        count += 1;
        if count == 4 {
            output.push((quartet[0] << 2) | (quartet[1] >> 4));
            output.push((quartet[1] << 4) | (quartet[2] >> 2));
            output.push((quartet[2] << 6) | quartet[3]);
            count = 0;
        }
    }

    match count {
        0 => Some(output),
        2 => {
            output.push((quartet[0] << 2) | (quartet[1] >> 4));
            Some(output)
        }
        3 => {
            output.push((quartet[0] << 2) | (quartet[1] >> 4));
            output.push((quartet[1] << 4) | (quartet[2] >> 2));
            Some(output)
        }
        _ => None,
    }
}

/// Parses FinalTerm / FreeDesktop semantic shell prompts (`OSC 133 ; A|B|C|D[;exit_code]`).
fn parse_osc_133(payload: &str) -> Option<ShellIntegrationEvent> {
    let mut parts = payload.split(';');
    let marker = parts.next()?.trim();
    match marker {
        "A" => Some(ShellIntegrationEvent::PromptStart),
        "B" => Some(ShellIntegrationEvent::CommandStart),
        "C" => Some(ShellIntegrationEvent::CommandExecuted),
        "D" => {
            let exit_code = parts.next().and_then(|raw| raw.trim().parse::<i32>().ok());
            Some(ShellIntegrationEvent::CommandFinished { exit_code })
        }
        _ => None,
    }
}

/// Parses OSC 9 payloads: `9;4;<state>[;<progress>]` (ConEmu progress) or `9;<message>` (notification).
fn parse_osc_9(payload: &str) -> Option<TerminalEvent> {
    if let Some(progress_rest) = payload.strip_prefix("4;") {
        let mut parts = progress_rest.split(';');
        let state_code = parts.next()?.trim();
        let state = match state_code {
            "0" => TerminalProgressState::Remove,
            "1" => TerminalProgressState::Set,
            "2" => TerminalProgressState::Error,
            "3" => TerminalProgressState::Indeterminate,
            "4" => TerminalProgressState::Pause,
            _ => return None,
        };
        let progress = parts
            .next()
            .and_then(|raw| raw.trim().parse::<u8>().ok())
            .filter(|&value| value <= MAX_PROGRESS_PERCENT);
        return Some(TerminalEvent::ProgressReport { state, progress });
    }

    // OSC 9;9;<path> is ConEmu's working-directory notification, not a user alert.
    if payload.starts_with("9;") {
        return None;
    }

    let body = payload.trim();
    if body.is_empty() {
        return None;
    }
    Some(TerminalEvent::DesktopNotification {
        title: String::new(),
        body: body.to_string(),
    })
}

/// Parses rxvt-unicode / Ghostty desktop notification sequences (`OSC 777 ; notify ; <title> ; <body>`).
fn parse_osc_777(payload: &str) -> Option<TerminalEvent> {
    let rest = payload.strip_prefix("notify;")?;
    let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
    let title = title.trim();
    let body = body.trim();
    if title.is_empty() && body.is_empty() {
        return None;
    }
    Some(TerminalEvent::DesktopNotification {
        title: title.to_string(),
        body: body.to_string(),
    })
}

/// Parses an OSC 8 hyperlink (`ESC ] 8 ; params ; uri ST`), accepting bounded `http(s)://` or `file://` URIs.
fn parse_osc_8_hyperlink(payload: &str) -> Option<String> {
    let (_params, raw_uri) = payload.split_once(';')?;
    let uri = raw_uri.trim();
    if uri.is_empty() || uri.len() > MAX_OSC8_HYPERLINK_BYTES {
        return None;
    }
    if !crate::selection::is_valid_extracted_url(uri) {
        return None;
    }
    Some(uri.to_string())
}

/// Maps a process exit code into the canonical terminal Session status (`0` / `None` -> `Stopped`, non-zero -> `Error`).
pub const fn status_for_exit_code(exit_code: Option<i32>) -> SessionStatus {
    match exit_code {
        Some(0) | None => SessionStatus::Stopped,
        Some(_) => SessionStatus::Error,
    }
}

/// Per-Session 4-layer zero-prompt-injection state machine (`Running`, `NeedsAttention`, `Stopped`, `Error`).
///
/// Higher layers override lower layers when active:
/// - Layer 1: OSC 7501, OSC 9;4, OSC 9 / 777 notifications, OSC 133, and BEL.
/// - Layer 2: Local `tcgetpgrp` foreground process liveness and PTY exit codes.
/// - Layer 3: PTY byte-activity bursts, post-Enter LLM grace window, and silence debounce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStateDetector {
    status: SessionStatus,
    is_focused: bool,
    exited: bool,
    osc7501_active: bool,
    progress_active: bool,
    /// `true` when Layer 1 OSC 7501 `Blocked` or OSC 9;4 `Pause` explicitly requested user input.
    explicitly_blocked: bool,
    /// `true` when OSC 7501 or Layer 2 footer telemetry currently reports `active_subagents > 0`.
    active_subagents: bool,
    /// Latest 4-way (+ `Unknown`) activity classification observed in bottom visible viewport rows.
    viewport_activity: ViewportActivity,
    /// `true` when an OSC 7501 `Done` or `Idle` completion was deferred while `active_subagents` was `true`.
    pending_completion_on_subagents_idle: bool,
    shell_at_prompt: bool,
    /// `true` when Layer 3 silence debounce settled an `Unknown` viewport to `Stopped`, allowing small resumed output bursts to wake back to `Running`.
    settled_from_silence: bool,
    had_work: bool,
    /// `true` when the current `SessionStatus::Error` originated from a visible `ViewportActivity::ErrorPrompt` banner.
    error_from_viewport: bool,
    last_liveness: Option<SessionProcessLiveness>,
    last_output_ms: Option<u64>,
    idle_prompt_since_ms: Option<u64>,
    activity_window_start_ms: u64,
    activity_window_bytes: usize,
    enter_grace_until_ms: Option<u64>,
    idle_enter_grace_until_ms: Option<u64>,
    awaiting_post_enter_burst: bool,
    suppress_redraw_output_until_ms: Option<u64>,
}

impl SessionStateDetector {
    /// Creates a new detector starting in `Running` for a freshly spawned Session.
    pub fn new(is_focused: bool) -> Self {
        Self {
            status: SessionStatus::Running,
            is_focused,
            exited: false,
            osc7501_active: false,
            progress_active: false,
            explicitly_blocked: false,
            active_subagents: false,
            viewport_activity: ViewportActivity::Unknown,
            pending_completion_on_subagents_idle: false,
            shell_at_prompt: false,
            settled_from_silence: false,
            had_work: false,
            error_from_viewport: false,
            last_liveness: None,
            last_output_ms: None,
            idle_prompt_since_ms: None,
            activity_window_start_ms: 0,
            activity_window_bytes: 0,
            enter_grace_until_ms: None,
            idle_enter_grace_until_ms: None,
            awaiting_post_enter_burst: false,
            suppress_redraw_output_until_ms: None,
        }
    }

    /// Returns the detector's current Session lifecycle status.
    pub fn status(&self) -> SessionStatus {
        self.status
    }

    /// Returns whether the Session's underlying process has already exited.
    pub fn is_exited(&self) -> bool {
        self.exited
    }

    /// Returns `true` when Layer 1 (`OSC 7501` or `OSC 9;4`) currently owns lifecycle status.
    pub const fn is_layer1_status_owned(&self) -> bool {
        self.osc7501_active || self.progress_active
    }

    /// Returns `true` when this Session is `Running` inside post-Enter grace awaiting its first output burst.
    pub fn is_thinking_grace(&self, now_ms: u64) -> bool {
        let in_grace = self
            .enter_grace_until_ms
            .is_some_and(|until| now_ms < until);
        self.status == SessionStatus::Running && self.awaiting_post_enter_burst && in_grace
    }

    /// Classifies bottom visible terminal rows into `ActiveWork`, `InteractivePrompt`, `ErrorPrompt`, `IdlePrompt`, or `Unknown`.
    ///
    /// Scans bottom-up so the lowest (most recent) active work or permission UI takes precedence over
    /// older answered prompts, requires `"esc to cancel"` to appear without any interactive prompt cue,
    /// promotes a direct trailing `?` question immediately above a bare input box when no work is active,
    /// and flags explicit TUI error blocks directly above a bare TUI input prompt as `ErrorPrompt`.
    pub fn classify_viewport_activity(lines: &[String]) -> ViewportActivity {
        let mut saw_esc_to_cancel = false;
        let mut bare_prompt_index: Option<usize> = None;

        for (index, line) in lines.iter().enumerate().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if line_has_interactive_prompt_cue(&lower) {
                return ViewportActivity::InteractivePrompt;
            }
            if crate::telemetry::is_agy_subagent_tray_line(trimmed)
                || ACTIVE_INTERRUPT_HINTS
                    .iter()
                    .any(|hint| lower.contains(hint))
                || line_has_braille_spinner(trimmed)
                || line_is_claude_spinner_row(trimmed)
                || line_has_active_work_status(&lower)
            {
                return ViewportActivity::ActiveWork;
            }
            if lower.contains(ESC_TO_CANCEL_HINT) {
                saw_esc_to_cancel = true;
            }
            if bare_prompt_index.is_none()
                && (is_tui_input_prompt_line(lines, index) || is_bare_shell_prompt_line(trimmed))
            {
                bare_prompt_index = Some(index);
            }
        }

        if saw_esc_to_cancel {
            return ViewportActivity::ActiveWork;
        }

        if let Some(prompt_index) = bare_prompt_index {
            if is_tui_input_prompt_line(lines, prompt_index) {
                let above_lines = &lines[..prompt_index];
                if let Some(above_line) = above_lines
                    .iter()
                    .rev()
                    .map(|line| line.trim())
                    .find(|trimmed| !trimmed.is_empty() && !is_divider_or_border_line(trimmed))
                    && line_is_direct_question(above_line)
                    && !line_is_explicit_tui_error(above_line)
                {
                    return ViewportActivity::InteractivePrompt;
                }
                if has_error_block_above_prompt(above_lines) {
                    return ViewportActivity::ErrorPrompt;
                }
            }
            return ViewportActivity::IdlePrompt;
        }

        ViewportActivity::Unknown
    }

    /// Returns `true` when bottom visible viewport rows display an active working/thinking/interrupt indicator
    /// and do not show an interactive permission/confirmation dialog (`RULE-027`).
    pub fn has_active_work_indicator(lines: &[String]) -> bool {
        matches!(
            Self::classify_viewport_activity(lines),
            ViewportActivity::ActiveWork
        )
    }

    /// Updates whether background subagents are actively running (`count > 0`) from OSC 7501 or footer telemetry.
    ///
    /// While `count > 0`, the Session stays `Running` unless explicitly `Exited`, `Error`, Layer 1 `Blocked`/`Pause`,
    /// or waiting on a visible `InteractivePrompt`.
    pub fn on_active_subagents_changed(&mut self, count: u16, now_ms: u64) -> SessionStatus {
        if self.exited {
            return self.status;
        }

        let now_active = count > 0;
        let was_active = self.active_subagents;
        self.active_subagents = now_active;

        if now_active {
            let preserve_settled_osc7501 = !was_active
                && self.osc7501_active
                && self.status != SessionStatus::Running
                && self.status != SessionStatus::Error
                && !self.explicitly_blocked;
            if preserve_settled_osc7501 {
                self.pending_completion_on_subagents_idle = true;
            }
            self.had_work = true;
            self.settled_from_silence = false;
            self.idle_prompt_since_ms = None;
            self.idle_enter_grace_until_ms = None;
            self.shell_at_prompt = false;
            self.last_output_ms = Some(now_ms);
            self.suppress_redraw_output_until_ms = None;
            if (self.status != SessionStatus::Error || self.error_from_viewport)
                && !self.explicitly_blocked
                && !self.is_viewport_interactive_prompt()
            {
                self.error_from_viewport = false;
                self.status = SessionStatus::Running;
            }
        } else if was_active {
            self.last_output_ms = Some(now_ms);
            if std::mem::take(&mut self.pending_completion_on_subagents_idle)
                && self.status != SessionStatus::Error
                && !self.explicitly_blocked
            {
                self.finish_cleanly();
            } else if !self.is_layer1_status_owned() && !self.explicitly_blocked {
                match self.viewport_activity {
                    ViewportActivity::IdlePrompt if self.status == SessionStatus::Running => {
                        self.idle_prompt_since_ms = Some(now_ms);
                    }
                    ViewportActivity::ErrorPrompt if !self.in_idle_enter_grace(now_ms) => {
                        self.apply_viewport_error_prompt();
                    }
                    _ => {}
                }
            }
        }

        self.status
    }

    /// Applies a 4-way viewport activity classification observed from bottom visible terminal rows.
    ///
    /// - `ActiveWork` keeps `Running` and clears stale silence or viewport error banners.
    /// - `InteractivePrompt` immediately promotes to `NeedsAttention` (even while focused) unless `Exited`, authoritative `Error`, or Layer 1 `Working`.
    /// - `ErrorPrompt` transitions to `Error` (unless `Exited`, `active_subagents`, Layer 1 `Working`, or post-Enter grace).
    /// - `IdlePrompt` clears interactive/error prompt state and settles calm `Running` sessions to `Stopped` within `IDLE_PROMPT_SETTLE_MS`.
    pub fn on_viewport_activity_changed(
        &mut self,
        activity: ViewportActivity,
        now_ms: u64,
    ) -> SessionStatus {
        if self.exited {
            return self.status;
        }

        let previous = self.viewport_activity;
        let was_active = previous == ViewportActivity::ActiveWork;
        let was_interactive = previous == ViewportActivity::InteractivePrompt;
        self.viewport_activity = activity;

        match activity {
            ViewportActivity::ActiveWork => {
                self.had_work = true;
                self.settled_from_silence = false;
                self.idle_prompt_since_ms = None;
                self.idle_enter_grace_until_ms = None;
                self.shell_at_prompt = false;
                self.last_output_ms = Some(now_ms);
                self.suppress_redraw_output_until_ms = None;
                if (self.status != SessionStatus::Error || self.error_from_viewport)
                    && !self.explicitly_blocked
                    && !self.is_layer1_status_owned()
                {
                    self.error_from_viewport = false;
                    self.status = SessionStatus::Running;
                }
            }
            ViewportActivity::InteractivePrompt => {
                self.settled_from_silence = false;
                self.idle_prompt_since_ms = None;
                self.idle_enter_grace_until_ms = None;
                self.awaiting_post_enter_burst = false;
                self.enter_grace_until_ms = None;
                let layer1_working =
                    self.is_layer1_status_owned() && self.status == SessionStatus::Running;
                if (self.status != SessionStatus::Error || self.error_from_viewport)
                    && !layer1_working
                {
                    self.error_from_viewport = false;
                    self.status = SessionStatus::NeedsAttention;
                }
            }
            ViewportActivity::ErrorPrompt => {
                self.settled_from_silence = false;
                self.idle_prompt_since_ms = None;
                self.awaiting_post_enter_burst = false;
                let layer1_working =
                    self.is_layer1_status_owned() && self.status == SessionStatus::Running;
                if !self.active_subagents && !layer1_working && !self.in_idle_enter_grace(now_ms) {
                    self.apply_viewport_error_prompt();
                }
            }
            ViewportActivity::IdlePrompt => {
                self.settled_from_silence = false;
                if was_active {
                    self.last_output_ms = Some(now_ms);
                }
                if !self.is_layer1_status_owned() && !self.explicitly_blocked {
                    if (self.error_from_viewport && self.status == SessionStatus::Error)
                        || (was_interactive && self.status == SessionStatus::NeedsAttention)
                    {
                        self.finish_cleanly();
                    } else if self.status == SessionStatus::Running
                        && !self.has_active_work_signal()
                    {
                        self.idle_prompt_since_ms.get_or_insert(now_ms);
                        self.maybe_settle_idle_prompt(now_ms);
                    }
                }
            }
            ViewportActivity::Unknown => {
                self.idle_prompt_since_ms = None;
                if was_active {
                    self.last_output_ms = Some(now_ms);
                }
                if was_interactive
                    && self.status == SessionStatus::NeedsAttention
                    && !self.explicitly_blocked
                    && !self.is_layer1_status_owned()
                {
                    self.had_work = true;
                    self.settled_from_silence = false;
                    self.last_output_ms = Some(now_ms);
                    self.status = SessionStatus::Running;
                }
            }
        }

        self.status
    }

    /// Updates whether the bottom visible viewport rows currently show active working/thinking/interrupt indicators (`RULE-027`).
    pub fn on_viewport_active_work_changed(
        &mut self,
        active_work: bool,
        now_ms: u64,
    ) -> SessionStatus {
        let activity = if active_work {
            ViewportActivity::ActiveWork
        } else {
            ViewportActivity::Unknown
        };
        self.on_viewport_activity_changed(activity, now_ms)
    }

    /// Applies a Layer 1 terminal event and returns the resulting Session status.
    pub fn on_terminal_event(&mut self, event: &TerminalEvent, now_ms: u64) -> SessionStatus {
        if self.exited {
            return self.status;
        }

        match event {
            TerminalEvent::ProgramStatus(program_status) => {
                self.apply_program_status(program_status, now_ms);
            }
            TerminalEvent::ProgressReport { state, .. } => {
                if !self.osc7501_active {
                    self.apply_progress_report(*state, now_ms);
                }
            }
            TerminalEvent::DesktopNotification { .. } | TerminalEvent::Bell => {
                // Only flag unfocused Sessions when neither OSC 7501 nor active subagents/error owns state.
                if !self.is_focused
                    && !self.osc7501_active
                    && !self.active_subagents
                    && self.status != SessionStatus::Error
                {
                    self.settled_from_silence = false;
                    self.status = SessionStatus::NeedsAttention;
                }
            }
            TerminalEvent::ShellIntegration(shell_event) => {
                self.apply_shell_integration(*shell_event, now_ms);
            }
            TerminalEvent::SessionTelemetry(telemetry) => {
                if let Some(count) = telemetry.active_subagents {
                    self.on_active_subagents_changed(count, now_ms);
                }
            }
            TerminalEvent::TitleChanged(_)
            | TerminalEvent::PtyWrite(_)
            | TerminalEvent::WorkingDirectoryChanged(_)
            | TerminalEvent::ClipboardWrite(_)
            | TerminalEvent::HyperlinkDiscovered(_) => {}
        }

        self.status
    }

    /// Records raw PTY output bytes for Layer 3 burst and silence tracking.
    pub fn on_output_bytes(&mut self, byte_count: usize, now_ms: u64) -> SessionStatus {
        if self.exited || byte_count == 0 {
            return self.status;
        }
        if self.is_viewport_calm_prompt() && !self.in_idle_enter_grace(now_ms) {
            return self.status;
        }

        if let Some(suppress_until) = self.suppress_redraw_output_until_ms {
            if now_ms < suppress_until {
                if self.status != SessionStatus::Running {
                    return self.status;
                }
            } else {
                self.suppress_redraw_output_until_ms = None;
            }
        }

        self.last_output_ms = Some(now_ms);
        // Clamp elapsed time at zero if callers pass a non-advancing timestamp.
        if now_ms.saturating_sub(self.activity_window_start_ms) >= OUTPUT_ACTIVITY_WINDOW_MS {
            self.activity_window_start_ms = now_ms;
            self.activity_window_bytes = 0;
        }
        // Saturate burst counters so prolonged output never overflows usize.
        self.activity_window_bytes = self.activity_window_bytes.saturating_add(byte_count);

        let idle_shell_prompt = self.shell_at_prompt
            || self
                .last_liveness
                .is_some_and(|liveness| !liveness.foreground_job_active);

        if self.settled_from_silence
            && !idle_shell_prompt
            && !self.is_layer1_status_owned()
            && self.status == SessionStatus::Stopped
        {
            self.had_work = true;
            self.settled_from_silence = false;
            self.status = SessionStatus::Running;
            return self.status;
        }

        if self.activity_window_bytes >= OUTPUT_BURST_THRESHOLD_BYTES && !idle_shell_prompt {
            self.had_work = true;
            self.settled_from_silence = false;
            self.awaiting_post_enter_burst = false;
            if !self.is_layer1_status_owned()
                && !matches!(
                    self.status,
                    SessionStatus::NeedsAttention | SessionStatus::Error
                )
            {
                self.status = SessionStatus::Running;
            }
        }

        self.status
    }

    /// Records user input sent to the PTY, clearing attention and opening the post-Enter grace window.
    pub fn on_user_input(&mut self, bytes: &[u8], now_ms: u64) -> SessionStatus {
        if self.exited || bytes.is_empty() {
            return self.status;
        }

        self.suppress_redraw_output_until_ms = None;

        if bytes.contains(&b'\r') || bytes.contains(&b'\n') {
            // Clamp deadline at u64::MAX so extreme monotonic timestamps never wrap.
            self.enter_grace_until_ms = Some(now_ms.saturating_add(POST_ENTER_GRACE_MS));
            self.idle_enter_grace_until_ms =
                Some(now_ms.saturating_add(IDLE_PROMPT_ENTER_GRACE_MS));
            self.idle_prompt_since_ms = None;
            self.awaiting_post_enter_burst = true;
            self.activity_window_start_ms = now_ms;
            self.activity_window_bytes = 0;
            self.last_output_ms = Some(now_ms);
            self.had_work = true;
            self.settled_from_silence = false;
            self.shell_at_prompt = false;
            self.error_from_viewport = false;
            self.clear_attention_for_work(true);
            self.status = SessionStatus::Running;
        } else if self.status == SessionStatus::NeedsAttention && !self.osc7501_active {
            self.settled_from_silence = false;
            self.clear_attention_for_work(false);
            self.status = SessionStatus::Running;
        }

        self.status
    }

    /// Applies Layer 2 OS foreground process liveness (`tcgetpgrp`).
    pub fn on_process_liveness(
        &mut self,
        liveness: SessionProcessLiveness,
        now_ms: u64,
    ) -> SessionStatus {
        if self.exited {
            return self.status;
        }

        let previous_foreground_active = self
            .last_liveness
            .map(|previous| previous.foreground_job_active);
        self.last_liveness = Some(liveness);

        match (previous_foreground_active, liveness.foreground_job_active) {
            (Some(false), true) => {
                self.had_work = true;
                self.settled_from_silence = false;
                self.idle_prompt_since_ms = None;
                self.error_from_viewport = false;
                self.shell_at_prompt = false;
                self.last_output_ms = Some(now_ms);
                if !self.is_layer1_status_owned() && self.status != SessionStatus::NeedsAttention {
                    self.status = SessionStatus::Running;
                }
            }
            (None, true) => {
                self.had_work = true;
                self.settled_from_silence = false;
                self.shell_at_prompt = false;
                self.last_output_ms = Some(now_ms);
                if !self.is_layer1_status_owned()
                    && !matches!(
                        self.status,
                        SessionStatus::NeedsAttention | SessionStatus::Error
                    )
                    && !self.is_viewport_calm_prompt()
                {
                    self.status = SessionStatus::Running;
                }
            }
            (Some(true), false) => {
                self.osc7501_active = false;
                self.progress_active = false;
                self.explicitly_blocked = false;
                self.active_subagents = false;
                self.viewport_activity = ViewportActivity::Unknown;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = true;
                self.enter_grace_until_ms = None;
                self.idle_enter_grace_until_ms = None;
                self.idle_prompt_since_ms = None;
                self.error_from_viewport = false;
                self.awaiting_post_enter_burst = false;
                self.suppress_redraw_output_until_ms = None;
                self.settled_from_silence = false;
                if self.status != SessionStatus::Error {
                    self.finish_cleanly();
                }
            }
            (None, false) => {
                // First liveness poll on a freshly spawned idle shell must not trigger a fake alert.
                self.shell_at_prompt = true;
                self.had_work = false;
                self.settled_from_silence = false;
            }
            _ => {}
        }

        self.status
    }

    /// Applies an authoritative PTY process exit event (`0` / `None` -> `Stopped`, non-zero -> `Error`).
    pub fn on_process_exit(&mut self, exit_code: Option<i32>) -> SessionStatus {
        self.exited = true;
        self.osc7501_active = false;
        self.progress_active = false;
        self.explicitly_blocked = false;
        self.active_subagents = false;
        self.viewport_activity = ViewportActivity::Unknown;
        self.pending_completion_on_subagents_idle = false;
        self.shell_at_prompt = false;
        self.settled_from_silence = false;
        self.had_work = false;
        self.error_from_viewport = false;
        self.idle_prompt_since_ms = None;
        self.enter_grace_until_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.awaiting_post_enter_burst = false;
        self.suppress_redraw_output_until_ms = None;
        self.status = status_for_exit_code(exit_code);
        self.status
    }

    /// Applies a PTY transport or backend error.
    pub fn on_backend_error(&mut self) -> SessionStatus {
        self.osc7501_active = false;
        self.progress_active = false;
        self.explicitly_blocked = false;
        self.active_subagents = false;
        self.viewport_activity = ViewportActivity::Unknown;
        self.pending_completion_on_subagents_idle = false;
        self.settled_from_silence = false;
        self.error_from_viewport = false;
        self.idle_prompt_since_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.awaiting_post_enter_burst = false;
        self.suppress_redraw_output_until_ms = None;
        self.status = SessionStatus::Error;
        self.status
    }

    /// Arms a short redraw-suppression window starting at `now_ms` so focus/resize TUI repaints on calm Sessions do not trigger false `Running` transitions.
    pub fn on_terminal_redraw(&mut self, now_ms: u64) {
        if self.exited {
            return;
        }
        let next_until = now_ms.saturating_add(FOCUS_REDRAW_SUPPRESSION_MS);
        self.suppress_redraw_output_until_ms = Some(match self.suppress_redraw_output_until_ms {
            Some(existing) => existing.max(next_until),
            None => next_until,
        });
    }

    /// Updates effective focus state for this Session.
    pub fn on_focus_changed(&mut self, is_focused: bool) -> SessionStatus {
        self.apply_focus_change(is_focused, None)
    }

    /// Updates effective focus state at monotonic timestamp `now_ms`, arming `FOCUS_REDRAW_SUPPRESSION_MS` whenever focus transitions.
    pub fn on_focus_changed_at(&mut self, is_focused: bool, now_ms: u64) -> SessionStatus {
        self.apply_focus_change(is_focused, Some(now_ms))
    }

    /// Applies a focus transition, optionally arming redraw suppression when focus actually changed (`RULE-027`).
    fn apply_focus_change(&mut self, is_focused: bool, now_ms: Option<u64>) -> SessionStatus {
        let focus_changed = self.is_focused != is_focused;
        self.is_focused = is_focused;
        if focus_changed {
            self.settled_from_silence = false;
            if let Some(timestamp_ms) = now_ms {
                self.on_terminal_redraw(timestamp_ms);
            }
        }
        self.status
    }

    /// Returns the exact monotonic millisecond timestamp when `on_tick` can next transition state, or `None` when idle.
    pub fn next_tick_deadline_ms(&self) -> Option<u64> {
        if self.exited
            || self.osc7501_active
            || self.progress_active
            || self.has_active_work_signal()
            || self.status != SessionStatus::Running
        {
            return None;
        }
        match self.viewport_activity {
            ViewportActivity::IdlePrompt => {
                let since = self.idle_prompt_since_ms?;
                let settle_deadline = since.saturating_add(IDLE_PROMPT_SETTLE_MS);
                Some(match self.idle_enter_grace_until_ms {
                    Some(grace_until) => settle_deadline.max(grace_until),
                    None => settle_deadline,
                })
            }
            ViewportActivity::ErrorPrompt => self.idle_enter_grace_until_ms,
            ViewportActivity::ActiveWork => None,
            ViewportActivity::InteractivePrompt | ViewportActivity::Unknown => {
                if !self.had_work {
                    return None;
                }
                let last_output = self.last_output_ms?;
                let silence_deadline = last_output.saturating_add(SILENCE_DEBOUNCE_MS);
                Some(match self.enter_grace_until_ms {
                    Some(grace_until) => silence_deadline.max(grace_until),
                    None => silence_deadline,
                })
            }
        }
    }

    /// Returns `true` when `on_tick(now_ms)` has reached its pending silence-debounce or idle-prompt settle deadline.
    pub fn is_tick_due(&self, now_ms: u64) -> bool {
        self.next_tick_deadline_ms()
            .is_some_and(|deadline| now_ms >= deadline)
    }

    /// Advances Layer 3 idle-prompt settle and silence-debounce fallback timers at monotonic timestamp `now_ms`.
    pub fn on_tick(&mut self, now_ms: u64) -> SessionStatus {
        if self.exited
            || self.osc7501_active
            || self.progress_active
            || self.has_active_work_signal()
            || self.status != SessionStatus::Running
        {
            return self.status;
        }

        match self.viewport_activity {
            ViewportActivity::IdlePrompt => {
                self.maybe_settle_idle_prompt(now_ms);
                return self.status;
            }
            ViewportActivity::ErrorPrompt => {
                if !self.in_idle_enter_grace(now_ms) {
                    self.apply_viewport_error_prompt();
                }
                return self.status;
            }
            ViewportActivity::ActiveWork => return self.status,
            ViewportActivity::InteractivePrompt | ViewportActivity::Unknown => {}
        }

        if !self.had_work {
            return self.status;
        }
        if self
            .enter_grace_until_ms
            .is_some_and(|grace_until| now_ms < grace_until)
        {
            return self.status;
        }

        let Some(last_output) = self.last_output_ms else {
            return self.status;
        };
        // Clamp elapsed silence at zero if callers pass a non-advancing timestamp.
        if now_ms.saturating_sub(last_output) < SILENCE_DEBOUNCE_MS {
            return self.status;
        }

        let at_idle_shell = self.shell_at_prompt
            || self
                .last_liveness
                .is_some_and(|liveness| !liveness.foreground_job_active);
        self.finish_cleanly();
        if !at_idle_shell {
            self.settled_from_silence = true;
        }
        self.status
    }

    /// Returns `true` when either active subagents or viewport working indicators confirm active execution.
    const fn has_active_work_signal(&self) -> bool {
        self.active_subagents || matches!(self.viewport_activity, ViewportActivity::ActiveWork)
    }

    /// Returns `true` when bottom visible viewport rows currently show an interactive permission/question prompt.
    const fn is_viewport_interactive_prompt(&self) -> bool {
        matches!(self.viewport_activity, ViewportActivity::InteractivePrompt)
    }

    /// Returns `true` when bottom visible viewport rows currently show a calm `IdlePrompt` or `ErrorPrompt`.
    const fn is_viewport_calm_prompt(&self) -> bool {
        matches!(
            self.viewport_activity,
            ViewportActivity::IdlePrompt | ViewportActivity::ErrorPrompt
        )
    }

    /// Returns `true` when `now_ms` falls inside the short post-Enter grace window for calm prompt viewports.
    fn in_idle_enter_grace(&self, now_ms: u64) -> bool {
        self.idle_enter_grace_until_ms
            .is_some_and(|grace_until| now_ms < grace_until)
    }

    /// Transitions a calm `Running` Session at `IdlePrompt` to `Stopped` once `IDLE_PROMPT_SETTLE_MS` and post-Enter grace elapse (`RULE-027`).
    fn maybe_settle_idle_prompt(&mut self, now_ms: u64) {
        if self.exited
            || self.is_layer1_status_owned()
            || self.has_active_work_signal()
            || self.status != SessionStatus::Running
            || self.viewport_activity != ViewportActivity::IdlePrompt
            || self.in_idle_enter_grace(now_ms)
        {
            return;
        }
        let Some(since_ms) = self.idle_prompt_since_ms else {
            return;
        };
        if now_ms.saturating_sub(since_ms) < IDLE_PROMPT_SETTLE_MS {
            return;
        }
        self.finish_cleanly();
    }

    /// Applies `SessionStatus::Error` sourced from a visible `ViewportActivity::ErrorPrompt` banner (`RULE-027`).
    fn apply_viewport_error_prompt(&mut self) {
        self.had_work = false;
        self.settled_from_silence = false;
        self.awaiting_post_enter_burst = false;
        self.idle_prompt_since_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.error_from_viewport = true;
        self.status = SessionStatus::Error;
    }

    /// Clears stale attention/progress flags when active work resumes, optionally releasing non-running OSC 7501 ownership.
    fn clear_attention_for_work(&mut self, clear_osc7501_if_not_running: bool) {
        self.settled_from_silence = false;
        self.progress_active = false;
        self.explicitly_blocked = false;
        self.pending_completion_on_subagents_idle = false;
        self.error_from_viewport = false;
        if matches!(
            self.viewport_activity,
            ViewportActivity::InteractivePrompt
                | ViewportActivity::ErrorPrompt
                | ViewportActivity::IdlePrompt
        ) {
            self.viewport_activity = ViewportActivity::Unknown;
        }
        if clear_osc7501_if_not_running
            && self.osc7501_active
            && self.status != SessionStatus::Running
        {
            self.osc7501_active = false;
        }
    }

    /// Applies an authoritative OSC 7501 program-status update to detector state.
    fn apply_program_status(&mut self, event: &ProgramStatusEvent, now_ms: u64) {
        self.idle_prompt_since_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.error_from_viewport = false;
        self.settled_from_silence = false;
        match event.state {
            ProgramStatusState::Working => {
                self.osc7501_active = true;
                self.explicitly_blocked = false;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = false;
                self.had_work = true;
                self.last_output_ms = Some(now_ms);
                self.suppress_redraw_output_until_ms = None;
                self.status = SessionStatus::Running;
            }
            ProgramStatusState::Blocked => {
                self.osc7501_active = true;
                self.explicitly_blocked = true;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = false;
                self.had_work = true;
                self.status = SessionStatus::NeedsAttention;
            }
            ProgramStatusState::Done | ProgramStatusState::Idle => {
                self.osc7501_active = true;
                self.explicitly_blocked = false;
                if self.active_subagents {
                    self.pending_completion_on_subagents_idle = true;
                    self.had_work = true;
                    self.status = SessionStatus::Running;
                } else {
                    self.pending_completion_on_subagents_idle = false;
                    self.finish_cleanly();
                }
            }
            ProgramStatusState::Error => {
                self.osc7501_active = true;
                self.explicitly_blocked = false;
                self.pending_completion_on_subagents_idle = false;
                self.status = SessionStatus::Error;
            }
            ProgramStatusState::Clear => {
                self.osc7501_active = false;
                self.explicitly_blocked = false;
                self.active_subagents = false;
                self.viewport_activity = ViewportActivity::Unknown;
                self.pending_completion_on_subagents_idle = false;
                if matches!(
                    self.status,
                    SessionStatus::NeedsAttention | SessionStatus::Error
                ) {
                    self.status = if self.shell_at_prompt
                        || self
                            .last_liveness
                            .is_some_and(|liveness| !liveness.foreground_job_active)
                    {
                        SessionStatus::Stopped
                    } else {
                        SessionStatus::Running
                    };
                }
            }
        }
    }

    /// Applies an OSC 9;4 progress-bar transition to detector state.
    fn apply_progress_report(&mut self, state: TerminalProgressState, now_ms: u64) {
        self.idle_prompt_since_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.error_from_viewport = false;
        self.settled_from_silence = false;
        match state {
            TerminalProgressState::Set | TerminalProgressState::Indeterminate => {
                self.progress_active = true;
                self.explicitly_blocked = false;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = false;
                self.had_work = true;
                self.last_output_ms = Some(now_ms);
                self.suppress_redraw_output_until_ms = None;
                self.status = SessionStatus::Running;
            }
            TerminalProgressState::Pause => {
                self.progress_active = true;
                self.explicitly_blocked = true;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = false;
                self.had_work = true;
                self.status = SessionStatus::NeedsAttention;
            }
            TerminalProgressState::Error => {
                self.progress_active = true;
                self.explicitly_blocked = false;
                self.pending_completion_on_subagents_idle = false;
                self.status = SessionStatus::Error;
            }
            TerminalProgressState::Remove => {
                self.progress_active = false;
                self.explicitly_blocked = false;
                if self.active_subagents {
                    self.had_work = true;
                    self.status = SessionStatus::Running;
                } else {
                    self.viewport_activity = ViewportActivity::Unknown;
                    if matches!(
                        self.status,
                        SessionStatus::Running
                            | SessionStatus::NeedsAttention
                            | SessionStatus::Error
                    ) {
                        self.finish_cleanly();
                    }
                }
            }
        }
    }

    /// Applies an OSC 133 shell-integration prompt/command lifecycle marker.
    fn apply_shell_integration(&mut self, event: ShellIntegrationEvent, now_ms: u64) {
        match event {
            ShellIntegrationEvent::CommandExecuted => {
                self.osc7501_active = false;
                self.progress_active = false;
                self.explicitly_blocked = false;
                self.active_subagents = false;
                self.viewport_activity = ViewportActivity::Unknown;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = false;
                self.settled_from_silence = false;
                self.had_work = true;
                self.error_from_viewport = false;
                self.idle_prompt_since_ms = None;
                self.idle_enter_grace_until_ms = None;
                self.last_output_ms = Some(now_ms);
                self.suppress_redraw_output_until_ms = None;
                self.status = SessionStatus::Running;
            }
            ShellIntegrationEvent::CommandFinished { exit_code } => {
                self.osc7501_active = false;
                self.progress_active = false;
                self.explicitly_blocked = false;
                self.active_subagents = false;
                self.viewport_activity = ViewportActivity::Unknown;
                self.pending_completion_on_subagents_idle = false;
                self.shell_at_prompt = true;
                self.enter_grace_until_ms = None;
                self.idle_enter_grace_until_ms = None;
                self.idle_prompt_since_ms = None;
                self.error_from_viewport = false;
                self.settled_from_silence = false;
                if exit_code.is_some_and(|code| code != 0) {
                    self.had_work = false;
                    self.status = SessionStatus::Error;
                } else {
                    self.finish_cleanly();
                }
            }
            ShellIntegrationEvent::PromptStart | ShellIntegrationEvent::CommandStart => {
                self.shell_at_prompt = true;
            }
        }
    }

    /// Settles completed or calm work cleanly to `Stopped` (`idle`), reserving `NeedsAttention` for explicit interactive prompts or alerts.
    fn finish_cleanly(&mut self) {
        self.had_work = false;
        self.settled_from_silence = false;
        self.error_from_viewport = false;
        self.idle_prompt_since_ms = None;
        self.idle_enter_grace_until_ms = None;
        self.awaiting_post_enter_burst = false;
        self.status = SessionStatus::Stopped;
    }
}

/// Returns `true` when `lower` matches an explicit interactive permission, confirmation, or menu cue.
fn line_has_interactive_prompt_cue(lower: &str) -> bool {
    INTERACTIVE_PROMPT_CUES
        .iter()
        .any(|cue| lower.contains(cue))
        || INTERACTIVE_MENU_OPTION_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// Returns `true` when `trimmed` is a bare coding-agent input box (`>`, `›`, or `❯`, optionally inside box borders).
fn is_bare_tui_prompt_line(trimmed: &str) -> bool {
    let inner = trimmed.trim_matches(['│', '┃']).trim();
    BARE_TUI_PROMPT_GLYPHS.contains(&inner)
}

/// Returns `true` when `lines[index]` is a coding-agent input box: a bare prompt glyph, one holding a
/// placeholder or unsent draft (`❯ Try "…"`) between horizontal rules (as Claude Code draws it), or a
/// borderless Codex composer (`› <placeholder or draft>`) directly above a Codex statusline row. A multi-line
/// or wrapped draft's indented continuation rows sit between the prompt row and the closing rule or statusline.
/// shortcut: a draft taller than the 14-row footer tail pushes its `❯` row out of view and reads Unknown; key on the closing rule and footer if that matters.
/// Rules are only the heavy box glyphs Claude draws, so ASCII `---` around a `> quote` never reads as an input box.
fn is_tui_input_prompt_line(lines: &[String], index: usize) -> bool {
    let Some(trimmed) = lines.get(index).map(|line| line.trim()) else {
        return false;
    };
    if is_bare_tui_prompt_line(trimmed) {
        return true;
    }
    let holds_text = BARE_TUI_PROMPT_GLYPHS.iter().any(|glyph| {
        trimmed
            .strip_prefix(glyph)
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    });
    let is_rule = |line: Option<&String>| {
        line.is_some_and(|line| line.trim().chars().all(|ch| matches!(ch, '─' | '━' | '═')))
    };
    let has_content = |line: &&String| !line.trim().is_empty();
    let ends_draft = |line: &&String| has_content(line) && !line.starts_with(char::is_whitespace);
    if holds_text
        && is_rule(lines[..index].iter().rev().find(has_content))
        && is_rule(lines[index + 1..].iter().find(ends_draft))
    {
        return true;
    }
    if trimmed
        .strip_prefix('›')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        && has_agent_statusline_below(&lines[index + 1..], crate::agent_detect::DetectedAgentKind::Codex)
    {
        return true;
    }
    trimmed
        .strip_prefix('✨')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        && has_agent_statusline_below(&lines[index + 1..], crate::agent_detect::DetectedAgentKind::Kimi)
}

/// Returns `true` when `line` is a statusline row matching `expected_agent` (`is_statusline_row` + footer token).
fn is_agent_statusline_row(line: &str, expected_agent: crate::agent_detect::DetectedAgentKind) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    crate::telemetry::is_statusline_row(&lower, &[])
        && crate::agent_detect::classify_statusline_footer_line(&lower) == Some(expected_agent)
}

/// Returns `true` when a statusline row for `expected_agent` appears below a borderless composer without
/// intervening non-indented prose rows (allowing blank lines, wrapped continuations, and `?` shortcut hints).
fn has_agent_statusline_below(
    below: &[String],
    expected_agent: crate::agent_detect::DetectedAgentKind,
) -> bool {
    for line in below {
        if is_agent_statusline_row(line, expected_agent) {
            return true;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && !line.starts_with(char::is_whitespace)
            && !trimmed.starts_with('?')
        {
            return false;
        }
    }
    false
}

/// Returns `true` when `trimmed` is an idle POSIX shell prompt ending with `%` or `$`.
fn is_bare_shell_prompt_line(trimmed: &str) -> bool {
    if matches!(trimmed, "$" | "%") {
        return true;
    }
    (trimmed.ends_with(" %") || trimmed.ends_with(" $"))
        && !trimmed.contains('│')
        && (trimmed.contains('@') || trimmed.contains('~') || trimmed.contains('/'))
}

/// Returns `true` when `trimmed` consists solely of horizontal rule / box-drawing chrome and whitespace.
fn is_divider_or_border_line(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '─' | '━'
                        | '═'
                        | '-'
                        | '_'
                        | '╭'
                        | '╮'
                        | '╰'
                        | '╯'
                        | '┌'
                        | '┐'
                        | '└'
                        | '┘'
                        | '├'
                        | '┤'
                        | '┬'
                        | '┴'
                        | '┼'
                        | '│'
                        | '┃'
                )
        })
}

/// Returns `true` when `trimmed` is a direct prose question ending with `?` above an input prompt.
fn line_is_direct_question(trimmed: &str) -> bool {
    trimmed.ends_with('?') && !trimmed.contains('│') && trimmed.chars().any(char::is_alphabetic)
}

/// Strips vertical box borders and leading `⎿` continuation glyphs from a candidate TUI error line (`RULE-027`).
fn strip_error_line_decorations(trimmed: &str) -> &str {
    trimmed
        .trim_matches(['│', '┃'])
        .trim()
        .trim_start_matches('⎿')
        .trim()
}

/// Returns `true` when `trimmed` starts with a fresh non-error assistant turn bullet or completion glyph.
fn line_starts_non_error_turn(trimmed: &str) -> bool {
    trimmed
        .chars()
        .next()
        .is_some_and(|ch| NON_ERROR_TURN_PREFIX_GLYPHS.contains(&ch))
}

/// Returns `true` when `raw_line` / `trimmed` is an indented or labelled continuation inside a TUI error block.
fn is_error_block_continuation_line(raw_line: &str, trimmed: &str) -> bool {
    if trimmed.starts_with('⎿') {
        return true;
    }
    let cleaned = strip_error_line_decorations(trimmed);
    let lower = cleaned.to_ascii_lowercase();
    if ERROR_BLOCK_CONTINUATION_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    (raw_line.starts_with(' ') || raw_line.starts_with('\t'))
        && !cleaned.starts_with("- ")
        && !cleaned.starts_with("* ")
}

/// Returns `true` when `trimmed` matches an explicit TUI error banner line without false-positiving on normal prose.
fn line_is_explicit_tui_error(trimmed: &str) -> bool {
    let cleaned = strip_error_line_decorations(trimmed);
    if cleaned.is_empty() {
        return false;
    }
    let lower = cleaned.to_ascii_lowercase();

    if let Some(after_warn) = lower.strip_prefix('⚠') {
        let rest = after_warn.trim_start_matches('\u{fe0f}').trim_start();
        return !rest.contains("0 error")
            && WARNING_BANNER_ERROR_KEYWORDS
                .iter()
                .any(|keyword| rest.contains(keyword));
    }

    if let Some(first_ch) = cleaned.chars().next()
        && CROSS_ERROR_GLYPHS.contains(&first_ch)
    {
        let rest = lower
            .trim_start_matches(|ch: char| CROSS_ERROR_GLYPHS.contains(&ch) || ch == '\u{fe0f}')
            .trim_start();
        return rest == "error"
            || CROSS_BANNER_ERROR_PREFIXES
                .iter()
                .any(|prefix| rest.starts_with(prefix))
            || CROSS_BANNER_ERROR_CONTAINS
                .iter()
                .any(|needle| rest.contains(needle));
    }

    EXPLICIT_ERROR_LINE_EXACT.contains(&lower.as_str())
        || EXPLICIT_ERROR_LINE_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || lower.contains(": command failed: exit status")
}

/// Returns `true` when the block immediately above a bare TUI input prompt is an explicit TUI error banner.
fn has_error_block_above_prompt(lines_above: &[String]) -> bool {
    let mut scanned_content_lines = 0usize;
    let mut all_seen_are_continuations = true;

    for raw_line in lines_above.iter().rev() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if scanned_content_lines > 0 && !all_seen_are_continuations {
                break;
            }
            continue;
        }
        if is_divider_or_border_line(trimmed) {
            if scanned_content_lines > 0 {
                break;
            }
            continue;
        }

        if line_is_explicit_tui_error(trimmed) {
            return true;
        }
        if line_starts_non_error_turn(trimmed) {
            break;
        }

        scanned_content_lines += 1;
        if !is_error_block_continuation_line(raw_line, trimmed) {
            all_seen_are_continuations = false;
        }
        if scanned_content_lines >= MAX_ERROR_BLOCK_SCAN_LINES {
            break;
        }
    }

    false
}

/// Returns `true` when any status segment in `trimmed` begins with a Unicode braille spinner frame.
fn line_has_braille_spinner(trimmed: &str) -> bool {
    trimmed.split(STATUS_SEGMENT_DELIMITERS).any(|segment| {
        let cleaned = segment.trim_start().trim_start_matches(['[', '(']);
        cleaned
            .chars()
            .next()
            .is_some_and(|ch| BRAILLE_SPINNER_CHARS.contains(&ch))
    })
}

/// Returns `true` for Claude Code's live spinner row (`✢ Embellishing… (2s · …)` or multi-word/hyphenated
/// `✢ Auto-compacting… (4s · …)`), the only work cue left once a queued draft in the input box hides the footer's
/// `esc to interrupt`.
fn line_is_claude_spinner_row(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix(CLAUDE_SPINNER_GLYPHS) else {
        return false;
    };
    let Some((raw_verb, timer)) = rest.trim_start().split_once("\u{2026} (") else {
        return false;
    };
    let verb = raw_verb.trim();
    !verb.is_empty()
        && verb.len() <= 64
        && verb.chars().any(char::is_alphabetic)
        && verb
            .chars()
            .all(|ch| ch.is_alphabetic() || matches!(ch, ' ' | '-' | '\'' | '\u{2019}'))
        && timer.starts_with(|ch: char| ch.is_ascii_digit())
        && timer
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .starts_with(['s', 'm', 'h'])
}

/// Returns `true` when `lower` contains an active coding-agent `thinking…` / `working…` / timed `working (` / active verb indicator.
fn line_has_active_work_status(lower: &str) -> bool {
    if lower.contains("· thinking)") || lower.contains("(thinking)") {
        return true;
    }
    lower.split(STATUS_SEGMENT_DELIMITERS).any(|segment| {
        let raw_trimmed = segment.trim();
        let had_leading_symbol = raw_trimmed
            .chars()
            .next()
            .is_some_and(|ch| ACTIVE_STATUS_LEADING_SYMBOLS.contains(&ch));
        let cleaned = raw_trimmed
            .trim_start_matches(|ch: char| {
                ch.is_whitespace() || ACTIVE_STATUS_LEADING_SYMBOLS.contains(&ch)
            })
            .trim_start();
        let ellipsis_rest = cleaned
            .strip_prefix("thinking\u{2026}")
            .or_else(|| cleaned.strip_prefix("thinking..."))
            .or_else(|| cleaned.strip_prefix("working\u{2026}"))
            .or_else(|| cleaned.strip_prefix("working..."));
        if let Some(rest) = ellipsis_rest {
            let trimmed_rest = rest.trim_start();
            return trimmed_rest.is_empty() || trimmed_rest.starts_with('(');
        }
        let timed_paren_rest = cleaned
            .strip_prefix("working (")
            .or_else(|| cleaned.strip_prefix("thinking ("));
        if timed_paren_rest
            .and_then(|rest| rest.as_bytes().first())
            .is_some_and(u8::is_ascii_digit)
        {
            return true;
        }
        ACTIVE_WORK_STATUS_VERBS.iter().any(|verb| {
            let Some(rest) = cleaned.strip_prefix(verb) else {
                return false;
            };
            let rest_trimmed = rest.trim_start();
            if rest_trimmed.is_empty()
                || rest_trimmed.starts_with('\u{2026}')
                || rest_trimmed.starts_with("...")
            {
                return true;
            }
            had_leading_symbol && (rest.starts_with(' ') || rest.starts_with(':'))
        })
    })
}
