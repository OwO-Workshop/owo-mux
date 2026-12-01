use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[cfg(any(test, feature = "sim"))]
use crate::artifacts::ArtifactResolver;
use crate::artifacts::{ArtifactError, ArtifactKind, ResolvedArtifact};
use crate::buddies::{
    BuddyError, BuddyStateController, BuddyViewState, MAX_CUSTOM_SPRITE_DIM, parse_species_name,
};
use crate::controller::CockpitController;
#[cfg(any(test, feature = "sim"))]
use crate::domain::ArtifactTarget;
use crate::domain::{
    HostId, Panel, PanelSlot, Session, SessionId, SessionStatus, Ticket, TicketId, TicketState,
};
use crate::error::CoreError;
use crate::tickets::{CONFIG_RELATIVE_PATH, RepoSlug};

#[cfg(any(test, feature = "sim"))]
use crate::domain::Host;
use crate::runtime::CockpitRuntime;
use crate::session_backend::SessionBackend;
#[cfg(any(test, feature = "sim"))]
use crate::session_backend::SimSessionBackend;
use crate::terminal::TerminalBackend;
#[cfg(any(test, feature = "sim"))]
use crate::terminal::{SimTerminalBackend, TerminalSize};
#[cfg(any(test, feature = "sim"))]
use crate::tickets::{
    DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST, DispatchRequest, TicketFilter, TicketRecord,
    group_tickets, plan_worktree_dispatch,
};

/// Supported MCP JSON-RPC protocol revision advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Canonical MCP server name advertised in `initialize.result.serverInfo.name`.
pub const MCP_SERVER_NAME: &str = "code-buddy";
/// Relative path under `$HOME` for the user-only `0o600` macOS control Unix domain socket.
pub const DEFAULT_CONTROL_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/code-buddy/control.sock";
/// Maximum byte length of a Unix socket path that fits macOS's 104-byte `sockaddr_un.sun_path` with NUL terminator.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
/// Maximum byte length of a single newline-delimited JSON-RPC control or MCP message (1 MiB).
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 1_048_576;
/// Maximum JSON nesting depth allowed while parsing untrusted requests so stack overflow is impossible.
pub const MAX_JSON_DEPTH: usize = 64;
/// Maximum byte length accepted in a single `send_keys` payload (64 KiB).
pub const MAX_SEND_KEYS_BYTES: usize = 65_536;
/// Maximum byte length of a registered custom Rust -> WASM Panel identifier.
pub const MAX_WASM_PANEL_ID_LEN: usize = 64;
/// Maximum decoded RGBA byte count for a custom Buddy sprite (`128 * 128 * 4`).
const MAX_CUSTOM_SPRITE_RGBA_BYTES: usize =
    (MAX_CUSTOM_SPRITE_DIM as usize) * (MAX_CUSTOM_SPRITE_DIM as usize) * 4;
/// Standard JSON-RPC 2.0 parse error code.
pub const JSONRPC_PARSE_ERROR: i64 = -32700;
/// Standard JSON-RPC 2.0 invalid request error code.
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
/// Standard JSON-RPC 2.0 method not found error code.
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
/// Standard JSON-RPC 2.0 invalid params error code.
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
/// Standard JSON-RPC 2.0 internal error code.
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// Application JSON-RPC error code returned fail-closed when an `orchestrate` tool is called without opt-in.
pub const JSONRPC_CAPABILITY_DENIED: i64 = -32001;
/// Application JSON-RPC error code returned when a tool fails at execution time (unknown Session, bad path, etc.).
pub const JSONRPC_EXECUTION_ERROR: i64 = -32002;
/// Default terminal columns used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_TERMINAL_COLS: u16 = 80;
/// Default terminal rows used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_TERMINAL_ROWS: u16 = 24;
/// Default terminal cell width in pixels used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_CELL_WIDTH_PX: u32 = 8;
/// Default terminal cell height in pixels used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_CELL_HEIGHT_PX: u32 = 16;

/// Minimal zero-dependency JSON value used for MCP JSON-RPC 2.0 and control socket framing.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    /// Looks up a field when this value is a JSON object.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    /// Returns the object map if this value is `JsonValue::Object`.
    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Returns the array slice if this value is `JsonValue::Array`.
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Returns the string slice if this value is `JsonValue::String`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the boolean if this value is `JsonValue::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    /// Returns a signed 64-bit integer when this value is `JsonValue::Integer`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(num) => Some(*num),
            _ => None,
        }
    }

    /// Returns an unsigned 64-bit integer when this value is a non-negative `JsonValue::Integer`.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Integer(num) if *num >= 0 => u64::try_from(*num).ok(),
            _ => None,
        }
    }

    /// Serializes this value into compact, single-line RFC 8259 JSON safe for newline-delimited framing.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Integer(num) => out.push_str(&num.to_string()),
            Self::Float(num) => {
                if num.is_finite() {
                    out.push_str(&num.to_string());
                } else {
                    out.push_str("null");
                }
            }
            Self::String(text) => write_escaped_json_string(text, out),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (index, (key, value)) in map.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_escaped_json_string(key, out);
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_escaped_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                let _ = fmt::Write::write_fmt(out, format_args!("\\u{code:04x}"));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parses a single RFC 8259 JSON document with bounded recursion depth (`MAX_JSON_DEPTH`).
pub fn parse_json(input: &str) -> Result<JsonValue, ControlError> {
    if input.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ControlError::ParseError(format!(
            "JSON payload exceeds maximum {MAX_CONTROL_MESSAGE_BYTES} bytes"
        )));
    }
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let value = parser.parse_value(0)?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err(ControlError::ParseError(format!(
            "unexpected trailing content at byte {}",
            parser.pos
        )));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn error(&self, message: impl Into<String>) -> ControlError {
        ControlError::ParseError(format!("{} (byte {})", message.into(), self.pos))
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, ControlError> {
        if depth >= MAX_JSON_DEPTH {
            return Err(self.error("maximum JSON nesting depth exceeded"));
        }
        self.skip_whitespace();
        let Some(byte) = self.peek() else {
            return Err(self.error("unexpected end of JSON input"));
        };
        match byte {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(self.error(format!("unexpected token byte 0x{byte:02x}"))),
        }
    }

    fn expect_literal(
        &mut self,
        expected: &[u8],
        value: JsonValue,
    ) -> Result<JsonValue, ControlError> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(self.error("invalid JSON literal"))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, ControlError> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }

        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected string object key"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(self.error("expected ':' after object key"));
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(self.error("expected ',' or '}' in object")),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, ControlError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            items.push(self.parse_value(depth)?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.error("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ControlError> {
        self.pos += 1;
        let mut output = String::new();
        while let Some(byte) = self.peek() {
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(output);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(escaped) = self.peek() else {
                        return Err(self.error("unterminated string escape"));
                    };
                    self.pos += 1;
                    match escaped {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'b' => output.push('\u{08}'),
                        b'f' => output.push('\u{0C}'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        b'u' => {
                            let code_unit = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code_unit) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err(
                                        self.error("expected low surrogate after high surrogate")
                                    );
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.error("invalid UTF-16 low surrogate"));
                                }
                                let scalar = 0x10000
                                    + (((u32::from(code_unit) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(scalar)
                                    .ok_or_else(|| self.error("invalid Unicode scalar"))?;
                                output.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                                return Err(self.error("unexpected lone low surrogate"));
                            } else {
                                let ch = char::from_u32(u32::from(code_unit))
                                    .ok_or_else(|| self.error("invalid Unicode escape"))?;
                                output.push(ch);
                            }
                        }
                        _ => return Err(self.error("invalid string escape character")),
                    }
                }
                0x00..=0x1F => return Err(self.error("unescaped control character in string")),
                _ => {
                    let start = self.pos;
                    while let Some(&next_byte) = self.bytes.get(self.pos) {
                        if next_byte == b'"' || next_byte == b'\\' || next_byte < 0x20 {
                            break;
                        }
                        self.pos += 1;
                    }
                    let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| self.error("invalid UTF-8 inside JSON string"))?;
                    output.push_str(slice);
                }
            }
        }
        Err(self.error("unterminated JSON string"))
    }

    fn parse_hex4(&mut self) -> Result<u16, ControlError> {
        let Some(hex_bytes) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(self.error("truncated \\uXXXX escape"));
        };
        if !hex_bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err(self.error("invalid hex digits in \\uXXXX escape"));
        }
        let hex_str =
            std::str::from_utf8(hex_bytes).map_err(|_| self.error("non-UTF-8 hex escape"))?;
        let value = u16::from_str_radix(hex_str, 16)
            .map_err(|_| self.error("invalid hex digits in \\uXXXX escape"))?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<JsonValue, ControlError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        if self.peek() == Some(b'0') {
            self.pos += 1;
            if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(self.error("leading zeros are not allowed in JSON numbers"));
            }
        } else {
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if self.pos == digits_start {
            return Err(self.error("expected digit in JSON number"));
        }
        let mut is_integer = true;
        if self.peek() == Some(b'.') {
            is_integer = false;
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == frac_start {
                return Err(self.error("expected fractional digit in JSON number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_integer = false;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == exp_start {
                return Err(self.error("expected exponent digit in JSON number"));
            }
        }

        let number_str = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.error("invalid UTF-8 in number"))?;
        if is_integer && let Ok(int_val) = number_str.parse::<i64>() {
            return Ok(JsonValue::Integer(int_val));
        }
        let float_val = number_str
            .parse::<f64>()
            .map_err(|_| self.error("invalid JSON number"))?;
        if !float_val.is_finite() {
            return Err(self.error("non-finite JSON number"));
        }
        Ok(JsonValue::Float(float_val))
    }
}

/// Decodes a standard RFC 4648 base64 string (ignoring ASCII whitespace) with bounded output size.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, ControlError> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err(ControlError::InvalidParams {
            tool: "set_buddy_sprite".into(),
            message: "base64 string length must be a multiple of 4".into(),
        });
    }
    let estimated_len = (clean.len() / 4) * 3;
    if estimated_len > MAX_CUSTOM_SPRITE_RGBA_BYTES + 2 {
        return Err(ControlError::InvalidParams {
            tool: "set_buddy_sprite".into(),
            message: format!(
                "base64 sprite payload exceeds maximum {MAX_CUSTOM_SPRITE_RGBA_BYTES} bytes"
            ),
        });
    }

    let mut out = Vec::with_capacity(estimated_len);
    let chunk_count = clean.len() / 4;
    for (chunk_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = chunk_idx + 1 == chunk_count;
        let a = decode_base64_sextet(chunk[0])?;
        let b = decode_base64_sextet(chunk[1])?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';

        if (pad_c || pad_d) && !is_last {
            return Err(ControlError::InvalidParams {
                tool: "set_buddy_sprite".into(),
                message: "unexpected '=' padding before final base64 quartet".into(),
            });
        }
        if pad_c && !pad_d {
            return Err(ControlError::InvalidParams {
                tool: "set_buddy_sprite".into(),
                message: "invalid base64 padding sequence".into(),
            });
        }

        let c = if pad_c {
            0
        } else {
            decode_base64_sextet(chunk[2])?
        };
        let d = if pad_d {
            0
        } else {
            decode_base64_sextet(chunk[3])?
        };

        out.push((a << 2) | (b >> 4));
        if !pad_c {
            out.push((b << 4) | (c >> 2));
        }
        if !pad_d {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn decode_base64_sextet(byte: u8) -> Result<u8, ControlError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(ControlError::InvalidParams {
            tool: "set_buddy_sprite".into(),
            message: format!("invalid base64 character 0x{byte:02x}"),
        }),
    }
}

/// Typed domain errors returned across MCP protocol parsing, capability checks, and Unix control socket seams (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// Input JSON failed RFC 8259 parsing or exceeded message size/depth limits.
    ParseError(String),
    /// JSON-RPC 2.0 envelope was malformed (missing `jsonrpc: "2.0"` or `method`).
    InvalidRequest(String),
    /// Requested JSON-RPC method is not supported by the MCP server.
    MethodNotFound(String),
    /// Requested MCP tool name is not recognized.
    UnknownTool(String),
    /// Tool arguments failed schema or boundary validation before any mutation (`PROG-064`).
    InvalidParams { tool: String, message: String },
    /// Tool requires a higher capability tier (such as `orchestrate`) that is disabled fail-closed.
    CapabilityDenied {
        tool: String,
        tier: CapabilityTier,
        reason: String,
    },
    /// Unix domain socket path exceeded macOS's `sun_path` limit or contained invalid bytes.
    SocketPathTooLong {
        path: PathBuf,
        byte_len: usize,
        max_bytes: usize,
    },
    /// Another live Code Buddy instance is already listening on the target control socket.
    AlreadyListening { path: PathBuf },
    /// Control socket path pointed to an unsafe file type (symlink or non-socket) or failed mode verification.
    UnsafeSocketPath { path: PathBuf, reason: String },
    /// Running Code Buddy desktop app was not reachable on `control.sock`.
    ServerUnavailable { path: PathBuf, message: String },
    /// A control command failed during execution against the live cockpit state.
    ExecutionFailed(String),
    /// Wrapped core domain error.
    Core(CoreError),
    /// Wrapped Artifact validation error.
    Artifact(ArtifactError),
    /// Wrapped Buddy validation error.
    Buddy(BuddyError),
    /// Underlying OS I/O error with context.
    Io { context: String, message: String },
}

impl ControlError {
    /// Maps this error to its stable JSON-RPC 2.0 numeric error code (`PROG-069`).
    pub const fn jsonrpc_code(&self) -> i64 {
        match self {
            Self::ParseError(_) => JSONRPC_PARSE_ERROR,
            Self::InvalidRequest(_) => JSONRPC_INVALID_REQUEST,
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::UnknownTool(_) | Self::InvalidParams { .. } => JSONRPC_INVALID_PARAMS,
            Self::CapabilityDenied { .. } => JSONRPC_CAPABILITY_DENIED,
            Self::ExecutionFailed(_)
            | Self::Core(_)
            | Self::Artifact(_)
            | Self::Buddy(_)
            | Self::ServerUnavailable { .. } => JSONRPC_EXECUTION_ERROR,
            Self::SocketPathTooLong { .. }
            | Self::AlreadyListening { .. }
            | Self::UnsafeSocketPath { .. }
            | Self::Io { .. } => JSONRPC_INTERNAL_ERROR,
        }
    }
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError(msg) => write!(f, "JSON parse error: {msg}"),
            Self::InvalidRequest(msg) => write!(f, "invalid JSON-RPC request: {msg}"),
            Self::MethodNotFound(method) => write!(f, "unknown JSON-RPC method: {method}"),
            Self::UnknownTool(tool) => write!(f, "unknown MCP tool: {tool}"),
            Self::InvalidParams { tool, message } => {
                write!(f, "invalid parameters for tool `{tool}`: {message}")
            }
            Self::CapabilityDenied { tool, tier, reason } => {
                write!(
                    f,
                    "capability denied for `{tool}` (requires `{}` tier): {reason}",
                    tier.as_str()
                )
            }
            Self::SocketPathTooLong {
                path,
                byte_len,
                max_bytes,
            } => write!(
                f,
                "Unix socket path {} is {byte_len} bytes (max {max_bytes})",
                path.display()
            ),
            Self::AlreadyListening { path } => {
                write!(
                    f,
                    "another live Code Buddy instance is already listening on {}",
                    path.display()
                )
            }
            Self::UnsafeSocketPath { path, reason } => {
                write!(f, "unsafe control socket path {}: {reason}", path.display())
            }
            Self::ServerUnavailable { path, message } => {
                write!(
                    f,
                    "Code Buddy control socket {} is unavailable ({message}); launch Code Buddy first",
                    path.display()
                )
            }
            Self::ExecutionFailed(msg) => write!(f, "{msg}"),
            Self::Core(err) => write!(f, "{err}"),
            Self::Artifact(err) => write!(f, "{err}"),
            Self::Buddy(err) => write!(f, "{err}"),
            Self::Io { context, message } => write!(f, "{context}: {message}"),
        }
    }
}

impl std::error::Error for ControlError {}

impl From<CoreError> for ControlError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}

impl From<ArtifactError> for ControlError {
    fn from(value: ArtifactError) -> Self {
        Self::Artifact(value)
    }
}

impl From<BuddyError> for ControlError {
    fn from(value: BuddyError) -> Self {
        Self::Buddy(value)
    }
}

/// Capability tier governing each Code Buddy MCP tool per `ADR-0004`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapabilityTier {
    /// Read-only inspection and non-mutating focus navigation (enabled by default).
    Read,
    /// Visual customization: Panels, Artifacts, Rust -> WASM views, themes, and Buddies (enabled by default).
    Customize,
    /// High-privilege cross-session orchestration: `create_session`, `dispatch_ticket`, `send_keys` (fail-closed by default).
    Orchestrate,
}

impl CapabilityTier {
    /// Lowercase wire name for error reporting and tool metadata.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Customize => "customize",
            Self::Orchestrate => "orchestrate",
        }
    }
}

/// Fail-closed capability policy controlling whether high-privilege `orchestrate` tools are permitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct McpPolicy {
    pub allow_orchestrate: bool,
}

impl McpPolicy {
    /// Constructs an explicit `McpPolicy` with `allow_orchestrate` set to `enabled`.
    pub const fn with_orchestrate(enabled: bool) -> Self {
        Self {
            allow_orchestrate: enabled,
        }
    }

    /// Returns `true` when `tier` is permitted under this policy.
    pub const fn allows(&self, tier: CapabilityTier) -> bool {
        match tier {
            CapabilityTier::Read | CapabilityTier::Customize => true,
            CapabilityTier::Orchestrate => self.allow_orchestrate,
        }
    }

    /// Checks `command.tier()` against this policy and returns `ControlError::CapabilityDenied` fail-closed.
    pub fn authorize(&self, command: &ControlCommand) -> Result<(), ControlError> {
        let tier = command.tier();
        if self.allows(tier) {
            return Ok(());
        }
        Err(ControlError::CapabilityDenied {
            tool: command.tool_name().to_string(),
            tier,
            reason: "orchestrate tier is disabled by default; opt in via `--allow-orchestrate` or `[mcp] allow_orchestrate = true` in `~/.config/code-buddy/config.toml`".into(),
        })
    }
}

/// Parsed `[mcp]` configuration loaded from `~/.config/code-buddy/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpConfig {
    /// Explicitly opts into `orchestrate` tools (`create_session`, `dispatch_ticket`, `send_keys`). Defaults to `false`.
    pub allow_orchestrate: bool,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

impl McpConfig {
    /// Resolves the canonical config path (`$XDG_CONFIG_HOME/code-buddy/config.toml` or `~/.config/code-buddy/config.toml`).
    pub fn default_config_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Some(PathBuf::from(xdg).join("code-buddy/config.toml"));
        }
        let home = std::env::var("HOME").ok()?;
        if home.trim().is_empty() {
            return None;
        }
        Some(PathBuf::from(home).join(CONFIG_RELATIVE_PATH))
    }

    /// Loads `[mcp]` config from the default path, returning fail-closed defaults when missing (`PROG-074`).
    pub fn load_default() -> Result<Self, CoreError> {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(&path),
            None => Ok(Self::default()),
        }
    }

    /// Loads and strictly validates `[mcp]` config from `path`, treating missing files as fail-closed defaults (`PROG-074`).
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        let content = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(CoreError::InvalidConfig {
                    key: path.display().to_string(),
                    message: format!("failed to read config: {err}"),
                });
            }
        };
        parse_mcp_config(&content)
    }

    /// Resolves and validates the Unix control socket path using CLI override > config.toml > macOS default.
    pub fn resolve_socket_path(
        &self,
        cli_override: Option<&Path>,
    ) -> Result<PathBuf, ControlError> {
        let path = if let Some(override_path) = cli_override {
            override_path.to_path_buf()
        } else if let Some(configured) = &self.socket_path {
            configured.clone()
        } else {
            let home = std::env::var("HOME").map_err(|_| ControlError::UnsafeSocketPath {
                path: PathBuf::from(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH),
                reason: "HOME environment variable is not set".into(),
            })?;
            if home.trim().is_empty() {
                return Err(ControlError::UnsafeSocketPath {
                    path: PathBuf::from(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH),
                    reason: "HOME environment variable is empty".into(),
                });
            }
            default_app_control_socket_path(Path::new(&home))
        };
        validate_unix_socket_path(&path)?;
        Ok(path)
    }
}

/// Computes the canonical macOS Application Support control socket path under `home_dir`.
pub fn default_app_control_socket_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH)
}

/// Validates that `path` is non-empty, NUL-free, and fits macOS's `sun_path` ceiling (`MAX_UNIX_SOCKET_PATH_BYTES`).
pub fn validate_unix_socket_path(path: &Path) -> Result<(), ControlError> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(ControlError::UnsafeSocketPath {
            path: path.to_path_buf(),
            reason: "socket path cannot be empty or contain NUL bytes".into(),
        });
    }
    if raw.len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(ControlError::SocketPathTooLong {
            path: path.to_path_buf(),
            byte_len: raw.len(),
            max_bytes: MAX_UNIX_SOCKET_PATH_BYTES,
        });
    }
    Ok(())
}

/// Parses and strictly validates the `[mcp]` table from `~/.config/code-buddy/config.toml` (`PROG-075`).
///
/// Sibling tables (`[hosts]`, `[tickets]`, `[dispatch]`, `[repos]`) are skipped cleanly so all Code Buddy
/// subsystems share one configuration file without adding a third-party TOML dependency (`PROG-026`).
pub fn parse_mcp_config(toml_source: &str) -> Result<McpConfig, CoreError> {
    let mut config = McpConfig::default();
    let mut in_mcp_section = false;
    let mut seen_allow_orchestrate = false;
    let mut seen_socket_path = false;

    for (index, raw_line) in toml_source.lines().enumerate() {
        let line_number = index + 1;
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }

        if let Some(after_open) = stripped.strip_prefix('[') {
            if let Some(inner) = after_open
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix("]]"))
            {
                if inner.trim().is_empty() {
                    return Err(CoreError::InvalidConfig {
                        key: format!("line {line_number}"),
                        message: "empty array-of-tables header".into(),
                    });
                }
                in_mcp_section = false;
                continue;
            }
            let Some(header) = after_open.strip_suffix(']') else {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "unclosed table header".into(),
                });
            };
            let trimmed_header = header.trim();
            if trimmed_header.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "empty table header".into(),
                });
            }
            in_mcp_section = trimmed_header == "mcp";
            continue;
        }

        if !in_mcp_section {
            continue;
        }

        let Some((raw_key, raw_value)) = stripped.split_once('=') else {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: "expected `key = value` inside [mcp]".into(),
            });
        };
        let key = raw_key.trim();
        let value = raw_value.trim();

        match key {
            "allow_orchestrate" => {
                if seen_allow_orchestrate {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.allow_orchestrate".into(),
                        message: format!("duplicate key on line {line_number}"),
                    });
                }
                seen_allow_orchestrate = true;
                config.allow_orchestrate = match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(CoreError::InvalidConfig {
                            key: "mcp.allow_orchestrate".into(),
                            message: format!(
                                "expected boolean true/false on line {line_number}, got {value:?}"
                            ),
                        });
                    }
                };
            }
            "socket_path" => {
                if seen_socket_path {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: format!("duplicate key on line {line_number}"),
                    });
                }
                seen_socket_path = true;
                let parsed = parse_toml_quoted_string(value, "mcp.socket_path", line_number)?;
                let trimmed = parsed.trim();
                if trimmed.is_empty() || trimmed.contains('\0') {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: format!(
                            "socket_path cannot be empty or contain NUL on line {line_number}"
                        ),
                    });
                }
                config.socket_path = Some(PathBuf::from(trimmed));
            }
            other => {
                return Err(CoreError::InvalidConfig {
                    key: format!("mcp.{other}"),
                    message: format!("unknown key inside [mcp] on line {line_number}"),
                });
            }
        }
    }

    Ok(config)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_toml_quoted_string(raw: &str, key: &str, line_number: usize) -> Result<String, CoreError> {
    if let Some(inner) = raw
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
    {
        if inner.contains('\'') {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: format!("unexpected single quote on line {line_number}"),
            });
        }
        return Ok(inner.to_string());
    }
    let Some(inner) = raw
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("expected quoted string on line {line_number}, got {raw:?}"),
        });
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: format!("unescaped quote on line {line_number}"),
            });
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            other => {
                return Err(CoreError::InvalidConfig {
                    key: key.into(),
                    message: format!("unsupported escape \\{other:?} on line {line_number}"),
                });
            }
        }
    }
    Ok(out)
}

/// Curated color presets selectable via `set_theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    Midnight,
    Nord,
    Gruvbox,
    Catppuccin,
    SlateLight,
}

impl ThemePreset {
    /// Parses a case-insensitive preset identifier.
    pub fn parse(raw: &str) -> Result<Self, ControlError> {
        let normalized = raw.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        match normalized.as_str() {
            "midnight" | "default" => Ok(Self::Midnight),
            "nord" => Ok(Self::Nord),
            "gruvbox" => Ok(Self::Gruvbox),
            "catppuccin" | "catppuccin-mocha" => Ok(Self::Catppuccin),
            "slate-light" | "light" => Ok(Self::SlateLight),
            _ => Err(ControlError::InvalidParams {
                tool: "set_theme".into(),
                message: format!(
                    "unknown theme preset `{raw}` (expected midnight, nord, gruvbox, catppuccin, or slate-light)"
                ),
            }),
        }
    }

    /// Canonical lowercase wire name for this preset.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Midnight => "midnight",
            Self::Nord => "nord",
            Self::Gruvbox => "gruvbox",
            Self::Catppuccin => "catppuccin",
            Self::SlateLight => "slate-light",
        }
    }
}

/// Complete live RGB color palette applied across every Code Buddy GPUI Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub bg_window: u32,
    pub bg_panel: u32,
    pub bg_surface: u32,
    pub bg_surface_active: u32,
    pub bg_surface_hover: u32,
    pub border_subtle: u32,
    pub border_accent: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub status_running: u32,
    pub status_attention: u32,
    pub status_stopped: u32,
    pub status_error: u32,
    pub accent_primary: u32,
    pub accent_primary_hover: u32,
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self::from_preset(ThemePreset::Midnight)
    }
}

impl ThemeColors {
    /// Returns the curated `ThemeColors` for `preset`.
    pub const fn from_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::Midnight => Self {
                bg_window: 0x0B0E14,
                bg_panel: 0x11151F,
                bg_surface: 0x181E2C,
                bg_surface_active: 0x222C42,
                bg_surface_hover: 0x1D2537,
                border_subtle: 0x242D40,
                border_accent: 0x4C8DFF,
                text_primary: 0xE6EBF5,
                text_secondary: 0x94A3B8,
                text_muted: 0x64748B,
                status_running: 0x34D399,
                status_attention: 0xFBBF24,
                status_stopped: 0x64748B,
                status_error: 0xF87171,
                accent_primary: 0x3B82F6,
                accent_primary_hover: 0x2563EB,
            },
            ThemePreset::Nord => Self {
                bg_window: 0x242933,
                bg_panel: 0x2E3440,
                bg_surface: 0x3B4252,
                bg_surface_active: 0x434C5E,
                bg_surface_hover: 0x4C566A,
                border_subtle: 0x434C5E,
                border_accent: 0x88C0D0,
                text_primary: 0xECEFF4,
                text_secondary: 0xD8DEE9,
                text_muted: 0x8F9BB3,
                status_running: 0xA3BE8C,
                status_attention: 0xEBCB8B,
                status_stopped: 0x8F9BB3,
                status_error: 0xBF616A,
                accent_primary: 0x5E81AC,
                accent_primary_hover: 0x81A1C1,
            },
            ThemePreset::Gruvbox => Self {
                bg_window: 0x1D2021,
                bg_panel: 0x282828,
                bg_surface: 0x32302F,
                bg_surface_active: 0x3C3836,
                bg_surface_hover: 0x504945,
                border_subtle: 0x504945,
                border_accent: 0xFABD2F,
                text_primary: 0xEBDBB2,
                text_secondary: 0xD5C4A1,
                text_muted: 0x928374,
                status_running: 0xB8BB26,
                status_attention: 0xFABD2F,
                status_stopped: 0x928374,
                status_error: 0xFB4934,
                accent_primary: 0xFE8019,
                accent_primary_hover: 0xD65D0E,
            },
            ThemePreset::Catppuccin => Self {
                bg_window: 0x11111B,
                bg_panel: 0x181825,
                bg_surface: 0x1E1E2E,
                bg_surface_active: 0x313244,
                bg_surface_hover: 0x45475A,
                border_subtle: 0x313244,
                border_accent: 0x89B4FA,
                text_primary: 0xCDD6F4,
                text_secondary: 0xBAC2DE,
                text_muted: 0x7F849C,
                status_running: 0xA6E3A1,
                status_attention: 0xF9E2AF,
                status_stopped: 0x7F849C,
                status_error: 0xF38BA8,
                accent_primary: 0x89B4FA,
                accent_primary_hover: 0x74C7EC,
            },
            ThemePreset::SlateLight => Self {
                bg_window: 0xF8FAFC,
                bg_panel: 0xF1F5F9,
                bg_surface: 0xFFFFFF,
                bg_surface_active: 0xE2E8F0,
                bg_surface_hover: 0xE2E8F0,
                border_subtle: 0xCBD5E1,
                border_accent: 0x2563EB,
                text_primary: 0x0F172A,
                text_secondary: 0x334155,
                text_muted: 0x64748B,
                status_running: 0x059669,
                status_attention: 0xD97706,
                status_stopped: 0x64748B,
                status_error: 0xDC2626,
                accent_primary: 0x2563EB,
                accent_primary_hover: 0x1D4ED8,
            },
        }
    }

    /// Returns a copy of this palette with every present field in `overrides` applied.
    pub fn with_overrides(mut self, overrides: &ThemeOverrides) -> Self {
        if let Some(c) = overrides.bg_window {
            self.bg_window = c;
        }
        if let Some(c) = overrides.bg_panel {
            self.bg_panel = c;
        }
        if let Some(c) = overrides.bg_surface {
            self.bg_surface = c;
        }
        if let Some(c) = overrides.bg_surface_active {
            self.bg_surface_active = c;
        }
        if let Some(c) = overrides.bg_surface_hover {
            self.bg_surface_hover = c;
        }
        if let Some(c) = overrides.border_subtle {
            self.border_subtle = c;
        }
        if let Some(c) = overrides.border_accent {
            self.border_accent = c;
        }
        if let Some(c) = overrides.text_primary {
            self.text_primary = c;
        }
        if let Some(c) = overrides.text_secondary {
            self.text_secondary = c;
        }
        if let Some(c) = overrides.text_muted {
            self.text_muted = c;
        }
        if let Some(c) = overrides.status_running {
            self.status_running = c;
        }
        if let Some(c) = overrides.status_attention {
            self.status_attention = c;
        }
        if let Some(c) = overrides.status_stopped {
            self.status_stopped = c;
        }
        if let Some(c) = overrides.status_error {
            self.status_error = c;
        }
        if let Some(c) = overrides.accent_primary {
            self.accent_primary = c;
        }
        if let Some(c) = overrides.accent_primary_hover {
            self.accent_primary_hover = c;
        }
        self
    }

    /// Serializes the active palette tokens to `#RRGGBB` strings for MCP tool responses.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "bg_window".into(),
            JsonValue::String(format_hex_rgb(self.bg_window)),
        );
        map.insert(
            "bg_panel".into(),
            JsonValue::String(format_hex_rgb(self.bg_panel)),
        );
        map.insert(
            "bg_surface".into(),
            JsonValue::String(format_hex_rgb(self.bg_surface)),
        );
        map.insert(
            "bg_surface_active".into(),
            JsonValue::String(format_hex_rgb(self.bg_surface_active)),
        );
        map.insert(
            "bg_surface_hover".into(),
            JsonValue::String(format_hex_rgb(self.bg_surface_hover)),
        );
        map.insert(
            "border_subtle".into(),
            JsonValue::String(format_hex_rgb(self.border_subtle)),
        );
        map.insert(
            "border_accent".into(),
            JsonValue::String(format_hex_rgb(self.border_accent)),
        );
        map.insert(
            "text_primary".into(),
            JsonValue::String(format_hex_rgb(self.text_primary)),
        );
        map.insert(
            "text_secondary".into(),
            JsonValue::String(format_hex_rgb(self.text_secondary)),
        );
        map.insert(
            "text_muted".into(),
            JsonValue::String(format_hex_rgb(self.text_muted)),
        );
        map.insert(
            "status_running".into(),
            JsonValue::String(format_hex_rgb(self.status_running)),
        );
        map.insert(
            "status_attention".into(),
            JsonValue::String(format_hex_rgb(self.status_attention)),
        );
        map.insert(
            "status_stopped".into(),
            JsonValue::String(format_hex_rgb(self.status_stopped)),
        );
        map.insert(
            "status_error".into(),
            JsonValue::String(format_hex_rgb(self.status_error)),
        );
        map.insert(
            "accent_primary".into(),
            JsonValue::String(format_hex_rgb(self.accent_primary)),
        );
        map.insert(
            "accent_primary_hover".into(),
            JsonValue::String(format_hex_rgb(self.accent_primary_hover)),
        );
        JsonValue::Object(map)
    }
}

/// Optional per-token `#RRGGBB` color overrides supplied to `set_theme`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeOverrides {
    pub bg_window: Option<u32>,
    pub bg_panel: Option<u32>,
    pub bg_surface: Option<u32>,
    pub bg_surface_active: Option<u32>,
    pub bg_surface_hover: Option<u32>,
    pub border_subtle: Option<u32>,
    pub border_accent: Option<u32>,
    pub text_primary: Option<u32>,
    pub text_secondary: Option<u32>,
    pub text_muted: Option<u32>,
    pub status_running: Option<u32>,
    pub status_attention: Option<u32>,
    pub status_stopped: Option<u32>,
    pub status_error: Option<u32>,
    pub accent_primary: Option<u32>,
    pub accent_primary_hover: Option<u32>,
}

impl ThemeOverrides {
    /// Returns `true` when no color overrides are specified.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn from_json_object(map: &BTreeMap<String, JsonValue>) -> Result<Self, ControlError> {
        let mut overrides = Self::default();
        for (key, value) in map {
            let Some(hex_str) = value.as_str() else {
                return Err(ControlError::InvalidParams {
                    tool: "set_theme".into(),
                    message: format!("override `{key}` must be a #RRGGBB hex string"),
                });
            };
            let color = parse_hex_rgb(hex_str)?;
            match key.as_str() {
                "bg_window" => overrides.bg_window = Some(color),
                "bg_panel" => overrides.bg_panel = Some(color),
                "bg_surface" => overrides.bg_surface = Some(color),
                "bg_surface_active" => overrides.bg_surface_active = Some(color),
                "bg_surface_hover" => overrides.bg_surface_hover = Some(color),
                "border_subtle" => overrides.border_subtle = Some(color),
                "border_accent" => overrides.border_accent = Some(color),
                "text_primary" => overrides.text_primary = Some(color),
                "text_secondary" => overrides.text_secondary = Some(color),
                "text_muted" => overrides.text_muted = Some(color),
                "status_running" => overrides.status_running = Some(color),
                "status_attention" => overrides.status_attention = Some(color),
                "status_stopped" => overrides.status_stopped = Some(color),
                "status_error" => overrides.status_error = Some(color),
                "accent_primary" => overrides.accent_primary = Some(color),
                "accent_primary_hover" => overrides.accent_primary_hover = Some(color),
                other => {
                    return Err(ControlError::InvalidParams {
                        tool: "set_theme".into(),
                        message: format!("unknown theme color token `{other}`"),
                    });
                }
            }
        }
        Ok(overrides)
    }

    fn to_json_object(&self) -> BTreeMap<String, JsonValue> {
        let mut map = BTreeMap::new();
        let pairs: [(&str, Option<u32>); 16] = [
            ("bg_window", self.bg_window),
            ("bg_panel", self.bg_panel),
            ("bg_surface", self.bg_surface),
            ("bg_surface_active", self.bg_surface_active),
            ("bg_surface_hover", self.bg_surface_hover),
            ("border_subtle", self.border_subtle),
            ("border_accent", self.border_accent),
            ("text_primary", self.text_primary),
            ("text_secondary", self.text_secondary),
            ("text_muted", self.text_muted),
            ("status_running", self.status_running),
            ("status_attention", self.status_attention),
            ("status_stopped", self.status_stopped),
            ("status_error", self.status_error),
            ("accent_primary", self.accent_primary),
            ("accent_primary_hover", self.accent_primary_hover),
        ];
        for (name, maybe_color) in pairs {
            if let Some(color) = maybe_color {
                map.insert(name.into(), JsonValue::String(format_hex_rgb(color)));
            }
        }
        map
    }
}

fn parse_hex_rgb(raw: &str) -> Result<u32, ControlError> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ControlError::InvalidParams {
            tool: "set_theme".into(),
            message: format!("invalid RGB hex color `{raw}` (expected #RRGGBB)"),
        });
    }
    u32::from_str_radix(hex, 16).map_err(|_| ControlError::InvalidParams {
        tool: "set_theme".into(),
        message: format!("invalid RGB hex color `{raw}`"),
    })
}

fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00FF_FFFF)
}

/// Named Panel layout presets applied by `set_layout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    Default,
    Focus,
    Review,
}

impl LayoutPreset {
    /// Parses a case-insensitive layout preset name.
    pub fn parse(raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "focus" => Ok(Self::Focus),
            "review" => Ok(Self::Review),
            _ => Err(ControlError::InvalidParams {
                tool: "set_layout".into(),
                message: format!(
                    "unknown layout preset `{raw}` (expected default, focus, or review)"
                ),
            }),
        }
    }

    /// Lowercase wire identifier for this layout preset.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Focus => "focus",
            Self::Review => "review",
        }
    }

    /// Returns `(sidebar, buddies_sliver, tickets, artifact)` default visibilities for this preset.
    pub const fn panel_visibility(self) -> (bool, bool, bool, bool) {
        match self {
            Self::Default => (true, true, true, false),
            Self::Focus => (false, true, false, false),
            Self::Review => (true, true, false, true),
        }
    }
}

/// Metadata for a Rust -> WASM visualization Panel registered via `register_wasm_panel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredWasmPanel {
    pub id: String,
    pub title: String,
    pub path: String,
    pub resolved: ResolvedArtifact,
}

/// Sprite customization payload validated for `set_buddy_sprite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuddySpriteCommand {
    Species(crate::domain::BuddySpecies),
    CustomRgba {
        width: u32,
        height: u32,
        rgba_base64: String,
        rgba: Vec<u8>,
    },
    Clear,
}

/// Strongly-typed control command covering all 15 Code Buddy MCP tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    ListPanels,
    OpenArtifact {
        target: String,
        title: Option<String>,
    },
    RegisterWasmPanel {
        id: String,
        path: String,
        title: Option<String>,
        open: bool,
    },
    ReloadPanel {
        panel_id: Option<String>,
    },
    SetLayout {
        preset: Option<LayoutPreset>,
        sidebar: Option<bool>,
        buddies_sliver: Option<bool>,
        tickets: Option<bool>,
        artifact: Option<bool>,
    },
    SetTheme {
        preset: Option<ThemePreset>,
        overrides: ThemeOverrides,
    },
    SetBuddySprite {
        session_id: SessionId,
        sprite: BuddySpriteCommand,
    },
    SetBuddyNote {
        session_id: SessionId,
        note: Option<String>,
    },
    ListSessions {
        host_id: Option<HostId>,
        status: Option<SessionStatus>,
    },
    GetSessionStatus {
        session_id: SessionId,
    },
    FocusSession {
        session_id: SessionId,
    },
    ListTickets {
        state: Option<TicketState>,
        repository: Option<RepoSlug>,
    },
    CreateSession {
        host_id: Option<HostId>,
        title: Option<String>,
        working_directory: Option<String>,
        program: Option<String>,
        args: Vec<String>,
    },
    DispatchTicket {
        ticket_id: TicketId,
        host_id: Option<HostId>,
        agent: Option<String>,
    },
    SendKeys {
        session_id: SessionId,
        text: String,
        enter: bool,
        bracketed_paste: bool,
    },
}

impl ControlCommand {
    /// Returns the capability tier required to execute this command.
    pub const fn tier(&self) -> CapabilityTier {
        match self {
            Self::ListPanels
            | Self::ListSessions { .. }
            | Self::GetSessionStatus { .. }
            | Self::FocusSession { .. }
            | Self::ListTickets { .. } => CapabilityTier::Read,
            Self::OpenArtifact { .. }
            | Self::RegisterWasmPanel { .. }
            | Self::ReloadPanel { .. }
            | Self::SetLayout { .. }
            | Self::SetTheme { .. }
            | Self::SetBuddySprite { .. }
            | Self::SetBuddyNote { .. } => CapabilityTier::Customize,
            Self::CreateSession { .. } | Self::DispatchTicket { .. } | Self::SendKeys { .. } => {
                CapabilityTier::Orchestrate
            }
        }
    }

    /// Returns the canonical MCP tool name for this command.
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::ListPanels => "list_panels",
            Self::OpenArtifact { .. } => "open_artifact",
            Self::RegisterWasmPanel { .. } => "register_wasm_panel",
            Self::ReloadPanel { .. } => "reload_panel",
            Self::SetLayout { .. } => "set_layout",
            Self::SetTheme { .. } => "set_theme",
            Self::SetBuddySprite { .. } => "set_buddy_sprite",
            Self::SetBuddyNote { .. } => "set_buddy_note",
            Self::ListSessions { .. } => "list_sessions",
            Self::GetSessionStatus { .. } => "get_session_status",
            Self::FocusSession { .. } => "focus_session",
            Self::ListTickets { .. } => "list_tickets",
            Self::CreateSession { .. } => "create_session",
            Self::DispatchTicket { .. } => "dispatch_ticket",
            Self::SendKeys { .. } => "send_keys",
        }
    }

    /// Validates an MCP tool name and JSON arguments into a typed `ControlCommand` (`PROG-064`).
    pub fn from_tool_call(name: &str, arguments: &JsonValue) -> Result<Self, ControlError> {
        let empty = BTreeMap::new();
        let args = match arguments {
            JsonValue::Null => &empty,
            JsonValue::Object(map) => map,
            _ => {
                return Err(ControlError::InvalidParams {
                    tool: name.into(),
                    message: "arguments must be a JSON object".into(),
                });
            }
        };

        match name {
            "list_panels" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListPanels)
            }
            "open_artifact" => {
                reject_unknown_keys(name, args, &["target", "title"])?;
                let target = require_non_empty_string(name, args, "target")?;
                let title = optional_non_empty_string(name, args, "title")?;
                Ok(Self::OpenArtifact { target, title })
            }
            "register_wasm_panel" => {
                reject_unknown_keys(name, args, &["id", "path", "title", "open"])?;
                let id = require_non_empty_string(name, args, "id")?;
                validate_wasm_panel_id(&id)?;
                let path = require_non_empty_string(name, args, "path")?;
                let title = optional_non_empty_string(name, args, "title")?;
                let open = optional_bool(name, args, "open")?.unwrap_or(true);
                Ok(Self::RegisterWasmPanel {
                    id,
                    path,
                    title,
                    open,
                })
            }
            "reload_panel" => {
                reject_unknown_keys(name, args, &["panel_id"])?;
                let panel_id = optional_non_empty_string(name, args, "panel_id")?;
                Ok(Self::ReloadPanel { panel_id })
            }
            "set_layout" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["preset", "sidebar", "buddies_sliver", "tickets", "artifact"],
                )?;
                let preset = optional_non_empty_string(name, args, "preset")?
                    .map(|raw| LayoutPreset::parse(&raw))
                    .transpose()?;
                let sidebar = optional_bool(name, args, "sidebar")?;
                let buddies_sliver = optional_bool(name, args, "buddies_sliver")?;
                let tickets = optional_bool(name, args, "tickets")?;
                let artifact = optional_bool(name, args, "artifact")?;
                if preset.is_none()
                    && sidebar.is_none()
                    && buddies_sliver.is_none()
                    && tickets.is_none()
                    && artifact.is_none()
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one of preset, sidebar, buddies_sliver, tickets, or artifact".into(),
                    });
                }
                Ok(Self::SetLayout {
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                })
            }
            "set_theme" => {
                reject_unknown_keys(name, args, &["preset", "overrides"])?;
                let preset = optional_non_empty_string(name, args, "preset")?
                    .map(|raw| ThemePreset::parse(&raw))
                    .transpose()?;
                let overrides = match args.get("overrides") {
                    None | Some(JsonValue::Null) => ThemeOverrides::default(),
                    Some(JsonValue::Object(map)) => ThemeOverrides::from_json_object(map)?,
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "overrides must be a JSON object mapping token names to #RRGGBB hex strings".into(),
                        });
                    }
                };
                if preset.is_none() && overrides.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one of preset or overrides".into(),
                    });
                }
                Ok(Self::SetTheme { preset, overrides })
            }
            "set_buddy_sprite" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["session_id", "species", "custom_rgba", "clear"],
                )?;
                let session_id = require_session_id(name, args)?;
                let has_species =
                    matches!(args.get("species"), Some(v) if !matches!(v, JsonValue::Null));
                let has_custom =
                    matches!(args.get("custom_rgba"), Some(v) if !matches!(v, JsonValue::Null));
                let clear = optional_bool(name, args, "clear")?.unwrap_or(false);
                let chosen =
                    usize::from(has_species) + usize::from(has_custom) + usize::from(clear);
                if chosen != 1 {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify exactly one of `species`, `custom_rgba`, or `clear: true`"
                                .into(),
                    });
                }
                let sprite = if clear {
                    BuddySpriteCommand::Clear
                } else if has_species {
                    let raw_species = require_non_empty_string(name, args, "species")?;
                    let species = parse_species_name(&raw_species)?;
                    BuddySpriteCommand::Species(species)
                } else {
                    let Some(custom_map) = args.get("custom_rgba").and_then(JsonValue::as_object)
                    else {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message:
                                "custom_rgba must be an object with width, height, and rgba_base64"
                                    .into(),
                        });
                    };
                    reject_unknown_keys(name, custom_map, &["width", "height", "rgba_base64"])?;
                    let width = require_u32(name, custom_map, "width")?;
                    let height = require_u32(name, custom_map, "height")?;
                    let rgba_base64 = require_non_empty_string(name, custom_map, "rgba_base64")?;
                    let rgba = decode_base64(&rgba_base64)?;
                    BuddySpriteCommand::CustomRgba {
                        width,
                        height,
                        rgba_base64,
                        rgba,
                    }
                };
                Ok(Self::SetBuddySprite { session_id, sprite })
            }
            "set_buddy_note" => {
                reject_unknown_keys(name, args, &["session_id", "note"])?;
                let session_id = require_session_id(name, args)?;
                let note = match args.get("note") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(text)) => Some(text.clone()),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`note` must be a string or null".into(),
                        });
                    }
                };
                Ok(Self::SetBuddyNote { session_id, note })
            }
            "list_sessions" => {
                reject_unknown_keys(name, args, &["host_id", "status"])?;
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let status = optional_non_empty_string(name, args, "status")?
                    .map(|raw| parse_session_status(&raw))
                    .transpose()?;
                Ok(Self::ListSessions { host_id, status })
            }
            "get_session_status" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::GetSessionStatus { session_id })
            }
            "focus_session" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::FocusSession { session_id })
            }
            "list_tickets" => {
                reject_unknown_keys(name, args, &["state", "repository"])?;
                let state = optional_non_empty_string(name, args, "state")?
                    .map(|raw| parse_ticket_state(&raw))
                    .transpose()?;
                let repository = optional_non_empty_string(name, args, "repository")?
                    .map(|raw| {
                        RepoSlug::parse(&raw).map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })
                    })
                    .transpose()?;
                Ok(Self::ListTickets { state, repository })
            }
            "create_session" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["host_id", "title", "working_directory", "program", "args"],
                )?;
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let title = optional_non_empty_string(name, args, "title")?;
                let working_directory = optional_non_empty_string(name, args, "working_directory")?;
                let program = optional_non_empty_string(name, args, "program")?;
                let cmd_args = optional_string_array(name, args, "args")?;
                Ok(Self::CreateSession {
                    host_id,
                    title,
                    working_directory,
                    program,
                    args: cmd_args,
                })
            }
            "dispatch_ticket" => {
                reject_unknown_keys(name, args, &["ticket_id", "host_id", "agent"])?;
                let ticket_id = TicketId::new(require_non_empty_string(name, args, "ticket_id")?);
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let agent = optional_non_empty_string(name, args, "agent")?;
                Ok(Self::DispatchTicket {
                    ticket_id,
                    host_id,
                    agent,
                })
            }
            "send_keys" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["session_id", "text", "enter", "bracketed_paste"],
                )?;
                let session_id = require_session_id(name, args)?;
                let Some(text) = args.get("text").and_then(JsonValue::as_str) else {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "missing required string field `text`".into(),
                    });
                };
                if text.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`text` cannot be empty".into(),
                    });
                }
                if text.len() > MAX_SEND_KEYS_BYTES {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "`text` exceeds maximum {MAX_SEND_KEYS_BYTES} bytes ({})",
                            text.len()
                        ),
                    });
                }
                let enter = optional_bool(name, args, "enter")?.unwrap_or(false);
                let bracketed_paste =
                    optional_bool(name, args, "bracketed_paste")?.unwrap_or(false);
                Ok(Self::SendKeys {
                    session_id,
                    text: text.to_string(),
                    enter,
                    bracketed_paste,
                })
            }
            _ => Err(ControlError::UnknownTool(name.to_string())),
        }
    }

    /// Serializes this validated command back into JSON arguments for proxying over `control.sock`.
    pub fn to_wire_params(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::ListPanels => {}
            Self::OpenArtifact { target, title } => {
                map.insert("target".into(), JsonValue::String(target.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                map.insert("id".into(), JsonValue::String(id.clone()));
                map.insert("path".into(), JsonValue::String(path.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
                map.insert("open".into(), JsonValue::Bool(*open));
            }
            Self::ReloadPanel { panel_id } => {
                if let Some(panel_id) = panel_id {
                    map.insert("panel_id".into(), JsonValue::String(panel_id.clone()));
                }
            }
            Self::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => {
                if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.as_str().into()));
                }
                if let Some(val) = sidebar {
                    map.insert("sidebar".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = buddies_sliver {
                    map.insert("buddies_sliver".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = tickets {
                    map.insert("tickets".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = artifact {
                    map.insert("artifact".into(), JsonValue::Bool(*val));
                }
            }
            Self::SetTheme { preset, overrides } => {
                if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.as_str().into()));
                }
                if !overrides.is_empty() {
                    map.insert(
                        "overrides".into(),
                        JsonValue::Object(overrides.to_json_object()),
                    );
                }
            }
            Self::SetBuddySprite { session_id, sprite } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                match sprite {
                    BuddySpriteCommand::Species(species) => {
                        map.insert("species".into(), JsonValue::String(species.slug().into()));
                    }
                    BuddySpriteCommand::CustomRgba {
                        width,
                        height,
                        rgba_base64,
                        ..
                    } => {
                        let mut custom = BTreeMap::new();
                        custom.insert("width".into(), JsonValue::Integer(i64::from(*width)));
                        custom.insert("height".into(), JsonValue::Integer(i64::from(*height)));
                        custom.insert("rgba_base64".into(), JsonValue::String(rgba_base64.clone()));
                        map.insert("custom_rgba".into(), JsonValue::Object(custom));
                    }
                    BuddySpriteCommand::Clear => {
                        map.insert("clear".into(), JsonValue::Bool(true));
                    }
                }
            }
            Self::SetBuddyNote { session_id, note } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                match note {
                    Some(text) => map.insert("note".into(), JsonValue::String(text.clone())),
                    None => map.insert("note".into(), JsonValue::Null),
                };
            }
            Self::ListSessions { host_id, status } => {
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(status) = status {
                    map.insert("status".into(), JsonValue::String(status.as_str().into()));
                }
            }
            Self::GetSessionStatus { session_id } | Self::FocusSession { session_id } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
            }
            Self::ListTickets { state, repository } => {
                if let Some(state) = state {
                    map.insert("state".into(), JsonValue::String(state.as_str().into()));
                }
                if let Some(repo) = repository {
                    map.insert("repository".into(), JsonValue::String(repo.full_name()));
                }
            }
            Self::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
            } => {
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
                if let Some(dir) = working_directory {
                    map.insert("working_directory".into(), JsonValue::String(dir.clone()));
                }
                if let Some(program) = program {
                    map.insert("program".into(), JsonValue::String(program.clone()));
                }
                if !args.is_empty() {
                    map.insert(
                        "args".into(),
                        JsonValue::Array(args.iter().cloned().map(JsonValue::String).collect()),
                    );
                }
            }
            Self::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                map.insert(
                    "ticket_id".into(),
                    JsonValue::String(ticket_id.as_str().to_string()),
                );
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(agent) = agent {
                    map.insert("agent".into(), JsonValue::String(agent.clone()));
                }
            }
            Self::SendKeys {
                session_id,
                text,
                enter,
                bracketed_paste,
            } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                map.insert("text".into(), JsonValue::String(text.clone()));
                map.insert("enter".into(), JsonValue::Bool(*enter));
                map.insert("bracketed_paste".into(), JsonValue::Bool(*bracketed_paste));
            }
        }
        JsonValue::Object(map)
    }
}

fn validate_wasm_panel_id(id: &str) -> Result<(), ControlError> {
    if id.len() > MAX_WASM_PANEL_ID_LEN
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ControlError::InvalidParams {
            tool: "register_wasm_panel".into(),
            message: format!(
                "`id` must be 1..={MAX_WASM_PANEL_ID_LEN} ASCII alphanumeric, '-', or '_' characters"
            ),
        });
    }
    Ok(())
}

fn reject_unknown_keys(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
) -> Result<(), ControlError> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown parameter `{key}`"),
            });
        }
    }
    Ok(())
}

fn require_non_empty_string(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<String, ControlError> {
    let Some(value) = args.get(key).and_then(JsonValue::as_str) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("missing required string field `{key}`"),
        });
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` cannot be empty"),
        });
    }
    Ok(trimmed.to_string())
}

fn optional_non_empty_string(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("field `{key}` cannot be empty"),
                });
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a string"),
        }),
    }
}

fn optional_bool(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<bool>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a boolean"),
        }),
    }
}

fn optional_string_array(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(JsonValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("every entry in `{key}` must be a string"),
                    });
                };
                out.push(text.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be an array of strings"),
        }),
    }
}

fn require_u32(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<u32, ControlError> {
    let Some(raw) = args.get(key).and_then(JsonValue::as_u64) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("missing required unsigned integer field `{key}`"),
        });
    };
    u32::try_from(raw).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!("field `{key}` exceeds u32 range"),
    })
}

fn require_session_id(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<SessionId, ControlError> {
    let Some(value) = args.get("session_id") else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: "missing required field `session_id`".into(),
        });
    };
    let parsed = match value {
        JsonValue::Integer(num) if *num > 0 => u64::try_from(*num).ok(),
        JsonValue::String(raw) => {
            let trimmed = raw.trim();
            let numeric = trimmed.strip_prefix("session-").unwrap_or(trimmed);
            numeric.parse::<u64>().ok().filter(|id| *id > 0)
        }
        _ => None,
    };
    let Some(raw_id) = parsed else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: "`session_id` must be a positive integer or `session-<n>`".into(),
        });
    };
    Ok(SessionId::new(raw_id))
}

fn parse_session_status(raw: &str) -> Result<SessionStatus, ControlError> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "running" => Ok(SessionStatus::Running),
        "needs_attention" => Ok(SessionStatus::NeedsAttention),
        "stopped" => Ok(SessionStatus::Stopped),
        "error" => Ok(SessionStatus::Error),
        _ => Err(ControlError::InvalidParams {
            tool: "list_sessions".into(),
            message: format!(
                "unknown status `{raw}` (expected running, needs_attention, stopped, or error)"
            ),
        }),
    }
}

fn parse_ticket_state(raw: &str) -> Result<TicketState, ControlError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "frontier" => Ok(TicketState::Frontier),
        "active" => Ok(TicketState::Active),
        "blocked" => Ok(TicketState::Blocked),
        "closed" => Ok(TicketState::Closed),
        _ => Err(ControlError::InvalidParams {
            tool: "list_tickets".into(),
            message: format!(
                "unknown ticket state `{raw}` (expected frontier, active, blocked, or closed)"
            ),
        }),
    }
}

/// Converts a `SessionId` into a JSON integer (falling back to `"session-N"` if above `i64::MAX`).
pub fn session_id_to_json(session_id: SessionId) -> JsonValue {
    match i64::try_from(session_id.raw()) {
        Ok(int_val) => JsonValue::Integer(int_val),
        Err(_) => JsonValue::String(session_id.to_string()),
    }
}

/// Wire identifier for an `ArtifactKind` returned in MCP JSON payloads.
pub const fn artifact_kind_wire_name(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::LiveUrl => "live_url",
        ArtifactKind::LocalHtmlFile => "local_html_file",
        ArtifactKind::LocalHtmlDirectory => "local_html_directory",
        ArtifactKind::WasmModuleDirectory => "wasm_module_directory",
    }
}

/// Shared layout application helper used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn apply_layout_to_runtime<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    preset: Option<LayoutPreset>,
    sidebar: Option<bool>,
    buddies_sliver: Option<bool>,
    tickets: Option<bool>,
    artifact: Option<bool>,
) -> Result<JsonValue, ControlError> {
    if let Some(layout_preset) = preset {
        let (p_sidebar, p_buddies, p_tickets, p_artifact) = layout_preset.panel_visibility();
        runtime.set_panel_visible(PanelSlot::Sidebar, p_sidebar)?;
        runtime.set_panel_visible(PanelSlot::BuddiesSliver, p_buddies)?;
        runtime.set_panel_visible(PanelSlot::Tickets, p_tickets)?;
        runtime.set_panel_visible(PanelSlot::Artifact, p_artifact)?;
    }
    if let Some(visible) = sidebar {
        runtime.set_panel_visible(PanelSlot::Sidebar, visible)?;
    }
    if let Some(visible) = buddies_sliver {
        runtime.set_panel_visible(PanelSlot::BuddiesSliver, visible)?;
    }
    if let Some(visible) = tickets {
        runtime.set_panel_visible(PanelSlot::Tickets, visible)?;
    }
    if let Some(visible) = artifact {
        runtime.set_panel_visible(PanelSlot::Artifact, visible)?;
    }

    let controller = runtime.controller();
    let mut out = BTreeMap::new();
    out.insert(
        "sidebar".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Sidebar)),
    );
    out.insert(
        "buddies_sliver".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::BuddiesSliver)),
    );
    out.insert(
        "terminal".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Terminal)),
    );
    out.insert(
        "tickets".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Tickets)),
    );
    out.insert(
        "artifact".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Artifact)),
    );
    Ok(JsonValue::Object(out))
}

/// Shared serializer for `list_panels` responses (`RULE-027`).
pub fn serialize_panels_payload(
    panels: &[Panel],
    wasm_panels: &BTreeMap<String, RegisteredWasmPanel>,
    active_wasm_id: Option<&str>,
) -> JsonValue {
    let serialized_panels: Vec<JsonValue> = panels
        .iter()
        .map(|panel| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(panel.id.as_str().into()));
            obj.insert("slot".into(), JsonValue::String(panel.slot.as_str().into()));
            obj.insert("title".into(), JsonValue::String(panel.title.clone()));
            obj.insert("visible".into(), JsonValue::Bool(panel.visible));
            JsonValue::Object(obj)
        })
        .collect();

    let serialized_wasm: Vec<JsonValue> = wasm_panels
        .values()
        .map(|entry| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(entry.id.clone()));
            obj.insert("title".into(), JsonValue::String(entry.title.clone()));
            obj.insert("path".into(), JsonValue::String(entry.path.clone()));
            obj.insert(
                "active".into(),
                JsonValue::Bool(active_wasm_id == Some(entry.id.as_str())),
            );
            JsonValue::Object(obj)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("panels".into(), JsonValue::Array(serialized_panels));
    root.insert("wasm_panels".into(), JsonValue::Array(serialized_wasm));
    JsonValue::Object(root)
}

/// Shared serializer for a single Session + Buddy status object (`RULE-027`).
pub fn serialize_session_payload(
    session: &Session,
    active_session_id: Option<SessionId>,
    buddy_view: Option<&BuddyViewState>,
) -> JsonValue {
    let mut obj = BTreeMap::new();
    obj.insert("session_id".into(), session_id_to_json(session.id));
    obj.insert("title".into(), JsonValue::String(session.title.clone()));
    obj.insert(
        "host_id".into(),
        JsonValue::String(session.host_id.to_string()),
    );
    obj.insert(
        "working_directory".into(),
        match &session.working_directory {
            Some(dir) => JsonValue::String(dir.clone()),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "status".into(),
        JsonValue::String(session.status.as_str().into()),
    );
    obj.insert(
        "unread_attention".into(),
        JsonValue::Bool(session.unread_attention),
    );
    obj.insert(
        "active".into(),
        JsonValue::Bool(active_session_id == Some(session.id)),
    );
    obj.insert(
        "linked_ticket_id".into(),
        match &session.linked_ticket_id {
            Some(ticket_id) => JsonValue::String(ticket_id.as_str().into()),
            None => JsonValue::Null,
        },
    );
    if let Some(view) = buddy_view {
        obj.insert(
            "buddy_species".into(),
            JsonValue::String(view.species.slug().into()),
        );
        obj.insert(
            "buddy_note".into(),
            match &view.note {
                Some(note) => JsonValue::String(note.clone()),
                None => JsonValue::Null,
            },
        );
        obj.insert(
            "has_custom_sprite".into(),
            JsonValue::Bool(view.custom_sprite.is_some()),
        );
    }
    JsonValue::Object(obj)
}

/// Shared serializer for `list_tickets` responses (`RULE-027`).
pub fn serialize_tickets_payload(
    tickets: &[Ticket],
    state_filter: Option<TicketState>,
    repo_filter: Option<&RepoSlug>,
) -> JsonValue {
    let items: Vec<JsonValue> = tickets
        .iter()
        .filter(|ticket| state_filter.is_none_or(|state| ticket.state == state))
        .filter(|ticket| {
            repo_filter.is_none_or(|slug| ticket.repository.eq_ignore_ascii_case(&slug.full_name()))
        })
        .map(|ticket| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(ticket.id.as_str().into()));
            obj.insert(
                "number".into(),
                match i64::try_from(ticket.number) {
                    Ok(n) => JsonValue::Integer(n),
                    Err(_) => JsonValue::String(ticket.number.to_string()),
                },
            );
            obj.insert(
                "repository".into(),
                JsonValue::String(ticket.repository.clone()),
            );
            obj.insert("title".into(), JsonValue::String(ticket.title.clone()));
            obj.insert(
                "state".into(),
                JsonValue::String(ticket.state.as_str().into()),
            );
            obj.insert(
                "linked_session_id".into(),
                match ticket.linked_session_id {
                    Some(session_id) => session_id_to_json(session_id),
                    None => JsonValue::Null,
                },
            );
            JsonValue::Object(obj)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("tickets".into(), JsonValue::Array(items));
    JsonValue::Object(root)
}

/// Shared Buddy override execution helper used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn apply_buddy_sprite_command(
    controller: &CockpitController,
    buddies: &mut BuddyStateController,
    session_id: SessionId,
    sprite: BuddySpriteCommand,
) -> Result<JsonValue, ControlError> {
    if controller.session(session_id).is_none() {
        return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
    }
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session_id));
    match sprite {
        BuddySpriteCommand::Species(species) => {
            buddies.set_species_override(session_id, species);
            out.insert("mode".into(), JsonValue::String("species".into()));
            out.insert("species".into(), JsonValue::String(species.slug().into()));
        }
        BuddySpriteCommand::CustomRgba {
            width,
            height,
            rgba,
            ..
        } => {
            buddies.set_custom_sprite(session_id, width, height, rgba)?;
            out.insert("mode".into(), JsonValue::String("custom_rgba".into()));
            out.insert("width".into(), JsonValue::Integer(i64::from(width)));
            out.insert("height".into(), JsonValue::Integer(i64::from(height)));
        }
        BuddySpriteCommand::Clear => {
            buddies.clear_sprite_override(session_id);
            out.insert("mode".into(), JsonValue::String("default".into()));
        }
    }
    Ok(JsonValue::Object(out))
}

/// Shared Buddy note execution helper used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn apply_buddy_note_command(
    controller: &CockpitController,
    buddies: &mut BuddyStateController,
    session_id: SessionId,
    note: Option<String>,
) -> Result<JsonValue, ControlError> {
    if controller.session(session_id).is_none() {
        return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
    }
    buddies.set_note(session_id, note.clone())?;
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session_id));
    out.insert(
        "note".into(),
        match note {
            Some(text) => JsonValue::String(text.trim().to_string()),
            None => JsonValue::Null,
        },
    );
    Ok(JsonValue::Object(out))
}

/// Port trait implemented by the live Code Buddy desktop shell (`UnixControlClient` over `control.sock`)
/// and by `SimControlServer` in memory (`PROG-038`, `PROG-039`, `AGENTS.md`).
pub trait ControlServer: Send {
    /// Executes a validated `ControlCommand` and returns a structured JSON result payload.
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError>;
}

/// Pure-Rust MCP JSON-RPC 2.0 protocol handler enforcing the two-tier capability boundary.
pub struct McpServer<S: ControlServer> {
    policy: McpPolicy,
    backend: S,
}

impl<S: ControlServer> McpServer<S> {
    /// Creates an MCP protocol handler gated by `policy` over `backend`.
    pub const fn new(policy: McpPolicy, backend: S) -> Self {
        Self { policy, backend }
    }

    /// Returns a read-only reference to the underlying `ControlServer`.
    pub const fn backend(&self) -> &S {
        &self.backend
    }

    /// Returns a mutable reference to the underlying `ControlServer`.
    pub fn backend_mut(&mut self) -> &mut S {
        &mut self.backend
    }

    /// Returns the active capability policy.
    pub const fn policy(&self) -> McpPolicy {
        self.policy
    }

    /// Processes one newline-delimited JSON-RPC 2.0 request line, returning `None` for notifications.
    pub fn handle_json_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = match parse_json(trimmed) {
            Ok(value) => value,
            Err(err) => {
                return Some(jsonrpc_error_line(
                    JsonValue::Null,
                    err.jsonrpc_code(),
                    &err.to_string(),
                ));
            }
        };
        let Some(obj) = parsed.as_object() else {
            return Some(jsonrpc_error_line(
                JsonValue::Null,
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC request must be a JSON object",
            ));
        };
        let id = obj.get("id").cloned();
        let is_notification = id.is_none();

        if obj.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            if is_notification {
                return None;
            }
            return Some(jsonrpc_error_line(
                id.unwrap_or(JsonValue::Null),
                JSONRPC_INVALID_REQUEST,
                "missing or invalid `jsonrpc` version (expected \"2.0\")",
            ));
        }
        let Some(method) = obj.get("method").and_then(JsonValue::as_str) else {
            if is_notification {
                return None;
            }
            return Some(jsonrpc_error_line(
                id.unwrap_or(JsonValue::Null),
                JSONRPC_INVALID_REQUEST,
                "missing string field `method`",
            ));
        };

        if is_notification {
            // Standard MCP notifications (`notifications/initialized`, `notifications/cancelled`, etc.) never emit a reply.
            return None;
        }
        let response_id = id.unwrap_or(JsonValue::Null);
        let params = obj.get("params").cloned().unwrap_or(JsonValue::Null);

        match method {
            "initialize" => Some(jsonrpc_result_line(response_id, build_initialize_result())),
            "ping" => Some(jsonrpc_result_line(
                response_id,
                JsonValue::Object(BTreeMap::new()),
            )),
            "tools/list" => Some(jsonrpc_result_line(
                response_id,
                build_tools_list_result(self.policy),
            )),
            "tools/call" => Some(self.handle_tools_call(response_id, &params)),
            other => Some(jsonrpc_error_line(
                response_id,
                JSONRPC_METHOD_NOT_FOUND,
                &format!("unknown JSON-RPC method `{other}`"),
            )),
        }
    }

    fn handle_tools_call(&mut self, response_id: JsonValue, params: &JsonValue) -> String {
        let Some(params_obj) = params.as_object() else {
            return jsonrpc_error_line(
                response_id,
                JSONRPC_INVALID_PARAMS,
                "tools/call params must be a JSON object",
            );
        };
        let Some(tool_name) = params_obj.get("name").and_then(JsonValue::as_str) else {
            return jsonrpc_error_line(
                response_id,
                JSONRPC_INVALID_PARAMS,
                "tools/call requires string field `name`",
            );
        };
        let arguments = params_obj
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(BTreeMap::new()));

        let command = match ControlCommand::from_tool_call(tool_name, &arguments) {
            Ok(cmd) => cmd,
            Err(err) => {
                return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
            }
        };

        if let Err(err) = self.policy.authorize(&command) {
            return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        }

        match self.backend.execute(command) {
            Ok(payload) => jsonrpc_result_line(response_id, wrap_mcp_tool_success(payload)),
            Err(err @ ControlError::CapabilityDenied { .. }) => {
                jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string())
            }
            Err(err) => jsonrpc_result_line(response_id, wrap_mcp_tool_error(&err.to_string())),
        }
    }
}

/// Handles one JSON-RPC 2.0 `tools/call` request arriving directly on the `0o600` Unix control socket.
///
/// Reuses the exact same `ControlCommand` validation and fail-closed `McpPolicy` check as `McpServer`
/// (`RULE-027`) so raw socket clients can never bypass the `orchestrate` boundary.
pub fn handle_control_socket_line<F>(line: &str, policy: McpPolicy, mut dispatch: F) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
{
    let parsed = match parse_json(line.trim()) {
        Ok(value) => value,
        Err(err) => {
            return jsonrpc_error_line(JsonValue::Null, err.jsonrpc_code(), &err.to_string());
        }
    };
    let Some(obj) = parsed.as_object() else {
        return jsonrpc_error_line(
            JsonValue::Null,
            JSONRPC_INVALID_REQUEST,
            "control socket request must be a JSON object",
        );
    };
    let id = obj.get("id").cloned().unwrap_or(JsonValue::Null);
    if obj.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
        return jsonrpc_error_line(
            id,
            JSONRPC_INVALID_REQUEST,
            "missing or invalid `jsonrpc` version (expected \"2.0\")",
        );
    }
    let Some(method) = obj.get("method").and_then(JsonValue::as_str) else {
        return jsonrpc_error_line(id, JSONRPC_INVALID_REQUEST, "missing `method` field");
    };

    match method {
        "ping" => jsonrpc_result_line(id, JsonValue::Object(BTreeMap::new())),
        "tools/call" => {
            let Some(params_obj) = obj.get("params").and_then(JsonValue::as_object) else {
                return jsonrpc_error_line(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "tools/call requires params object",
                );
            };
            let Some(tool_name) = params_obj.get("name").and_then(JsonValue::as_str) else {
                return jsonrpc_error_line(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "tools/call requires string field `name`",
                );
            };
            let arguments = params_obj
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(BTreeMap::new()));

            let command = match ControlCommand::from_tool_call(tool_name, &arguments) {
                Ok(cmd) => cmd,
                Err(err) => return jsonrpc_error_line(id, err.jsonrpc_code(), &err.to_string()),
            };
            if let Err(err) = policy.authorize(&command) {
                return jsonrpc_error_line(id, err.jsonrpc_code(), &err.to_string());
            }
            match dispatch(command) {
                Ok(payload) => jsonrpc_result_line(id, payload),
                Err(err) => jsonrpc_error_line(id, err.jsonrpc_code(), &err.to_string()),
            }
        }
        other => jsonrpc_error_line(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("unsupported control socket method `{other}`"),
        ),
    }
}

/// Builds a compact JSON-RPC 2.0 `tools/call` request line for `UnixControlClient`.
pub fn encode_control_socket_request(id: i64, command: &ControlCommand) -> String {
    let mut params = BTreeMap::new();
    params.insert("name".into(), JsonValue::String(command.tool_name().into()));
    params.insert("arguments".into(), command.to_wire_params());

    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert("method".into(), JsonValue::String("tools/call".into()));
    req.insert("params".into(), JsonValue::Object(params));
    JsonValue::Object(req).to_json_string()
}

/// Parses a JSON-RPC 2.0 response line returned by `UnixControlListener`.
pub fn decode_control_socket_response(
    tool_name: &str,
    tier: CapabilityTier,
    line: &str,
) -> Result<JsonValue, ControlError> {
    let parsed = parse_json(line.trim())?;
    let Some(obj) = parsed.as_object() else {
        return Err(ControlError::ParseError(
            "control socket response must be a JSON object".into(),
        ));
    };
    if let Some(error_obj) = obj.get("error").and_then(JsonValue::as_object) {
        let code = error_obj
            .get("code")
            .and_then(JsonValue::as_i64)
            .unwrap_or(JSONRPC_INTERNAL_ERROR);
        let message = error_obj
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("control socket error")
            .to_string();
        return Err(match code {
            JSONRPC_CAPABILITY_DENIED => ControlError::CapabilityDenied {
                tool: tool_name.into(),
                tier,
                reason: message,
            },
            JSONRPC_INVALID_PARAMS => ControlError::InvalidParams {
                tool: tool_name.into(),
                message,
            },
            _ => ControlError::ExecutionFailed(message),
        });
    }
    obj.get("result")
        .cloned()
        .ok_or_else(|| ControlError::ParseError("control socket response missing `result`".into()))
}

fn jsonrpc_result_line(id: JsonValue, result: JsonValue) -> String {
    let mut obj = BTreeMap::new();
    obj.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    obj.insert("id".into(), id);
    obj.insert("result".into(), result);
    JsonValue::Object(obj).to_json_string()
}

fn jsonrpc_error_line(id: JsonValue, code: i64, message: &str) -> String {
    let mut err = BTreeMap::new();
    err.insert("code".into(), JsonValue::Integer(code));
    err.insert("message".into(), JsonValue::String(message.into()));

    let mut obj = BTreeMap::new();
    obj.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    obj.insert("id".into(), id);
    obj.insert("error".into(), JsonValue::Object(err));
    JsonValue::Object(obj).to_json_string()
}

fn wrap_mcp_tool_success(payload: JsonValue) -> JsonValue {
    let text = payload.to_json_string();
    let mut item = BTreeMap::new();
    item.insert("type".into(), JsonValue::String("text".into()));
    item.insert("text".into(), JsonValue::String(text));

    let mut result = BTreeMap::new();
    result.insert(
        "content".into(),
        JsonValue::Array(vec![JsonValue::Object(item)]),
    );
    result.insert("structuredContent".into(), payload);
    result.insert("isError".into(), JsonValue::Bool(false));
    JsonValue::Object(result)
}

fn wrap_mcp_tool_error(message: &str) -> JsonValue {
    let mut item = BTreeMap::new();
    item.insert("type".into(), JsonValue::String("text".into()));
    item.insert("text".into(), JsonValue::String(message.into()));

    let mut result = BTreeMap::new();
    result.insert(
        "content".into(),
        JsonValue::Array(vec![JsonValue::Object(item)]),
    );
    result.insert("isError".into(), JsonValue::Bool(true));
    JsonValue::Object(result)
}

fn build_initialize_result() -> JsonValue {
    let mut tools_cap = BTreeMap::new();
    tools_cap.insert("listChanged".into(), JsonValue::Bool(false));

    let mut capabilities = BTreeMap::new();
    capabilities.insert("tools".into(), JsonValue::Object(tools_cap));

    let mut server_info = BTreeMap::new();
    server_info.insert("name".into(), JsonValue::String(MCP_SERVER_NAME.into()));
    server_info.insert(
        "version".into(),
        JsonValue::String(env!("CARGO_PKG_VERSION").into()),
    );

    let mut result = BTreeMap::new();
    result.insert(
        "protocolVersion".into(),
        JsonValue::String(MCP_PROTOCOL_VERSION.into()),
    );
    result.insert("capabilities".into(), JsonValue::Object(capabilities));
    result.insert("serverInfo".into(), JsonValue::Object(server_info));
    JsonValue::Object(result)
}

fn build_tools_list_result(policy: McpPolicy) -> JsonValue {
    let mut tools = vec![
        tool_descriptor(
            "list_panels",
            "List Code Buddy Panels, their visibility, and any registered Rust -> WASM visualization panels.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_artifact",
            "Open a live http(s) URL, local HTML file, local HTML folder, or WASM directory in the docked Artifact Panel.",
            json_object_schema(
                &[
                    ("target", "string", "http(s) URL or local HTML/WASM path"),
                    ("title", "string", "Optional Artifact display title"),
                ],
                &["target"],
            ),
        ),
        tool_descriptor(
            "register_wasm_panel",
            "Register a validated Rust -> WASM visualization directory (index.html + .wasm) as a reloadable Panel.",
            json_object_schema(
                &[
                    ("id", "string", "Unique ASCII slug for the WASM Panel"),
                    (
                        "path",
                        "string",
                        "Local directory containing index.html and a .wasm module",
                    ),
                    ("title", "string", "Optional display title"),
                    (
                        "open",
                        "boolean",
                        "Whether to open the Panel immediately (default true)",
                    ),
                ],
                &["id", "path"],
            ),
        ),
        tool_descriptor(
            "reload_panel",
            "Reload the docked Artifact Panel, a registered WASM Panel by id, or refresh the Tickets Panel.",
            json_object_schema(
                &[(
                    "panel_id",
                    "string",
                    "Optional panel id ('artifact', 'tickets', or a registered WASM panel id)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "set_layout",
            "Update Panel visibility using a named preset (default, focus, review) and/or explicit per-Panel booleans.",
            json_object_schema(
                &[
                    (
                        "preset",
                        "string",
                        "Optional preset: default, focus, or review",
                    ),
                    ("sidebar", "boolean", "Show/hide the left Sidebar Panel"),
                    (
                        "buddies_sliver",
                        "boolean",
                        "Show/hide the top-middle Animal Buddies sliver",
                    ),
                    ("tickets", "boolean", "Show/hide the right Tickets Panel"),
                    ("artifact", "boolean", "Show/hide the docked Artifact Panel"),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "set_theme",
            "Switch the live Code Buddy theme preset (midnight, nord, gruvbox, catppuccin, slate-light) and/or #RRGGBB color overrides.",
            json_object_schema(
                &[
                    ("preset", "string", "Theme preset name"),
                    (
                        "overrides",
                        "object",
                        "Optional map of theme color token names to #RRGGBB hex values",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "set_buddy_sprite",
            "Customize a Session's Buddy with a built-in species, a custom RGBA base64 pixel grid, or clear: true.",
            json_object_schema(
                &[
                    ("session_id", "integer", "Target Session numeric id"),
                    (
                        "species",
                        "string",
                        "Built-in species: red_panda, cat, frog, fox, capybara, owl",
                    ),
                    (
                        "custom_rgba",
                        "object",
                        "Custom RGBA sprite {width, height, rgba_base64}",
                    ),
                    (
                        "clear",
                        "boolean",
                        "Clear sprite override back to default rotation",
                    ),
                ],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "set_buddy_note",
            "Set or clear (pass null) the compact inline note beside a Session's Buddy.",
            json_object_schema(
                &[
                    ("session_id", "integer", "Target Session numeric id"),
                    (
                        "note",
                        "string",
                        "Short note text (up to 32 chars) or null to clear",
                    ),
                ],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "list_sessions",
            "List active Sessions with their Host, status, unread attention flag, linked Ticket, and Buddy.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        "string",
                        "Optional Host id filter (e.g. mbp, mini)",
                    ),
                    (
                        "status",
                        "string",
                        "Optional status filter: running, needs_attention, stopped, error",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "get_session_status",
            "Inspect live status, working directory, linked Ticket, and Buddy metadata for a single Session.",
            json_object_schema(
                &[("session_id", "integer", "Target Session numeric id")],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "focus_session",
            "Switch active cockpit focus to the given Session and clear its unread attention badge.",
            json_object_schema(
                &[("session_id", "integer", "Target Session numeric id")],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "list_tickets",
            "List tracked open Tickets grouped by Frontier, Active, or Blocked state.",
            json_object_schema(
                &[
                    (
                        "state",
                        "string",
                        "Optional state filter: frontier, active, blocked, closed",
                    ),
                    ("repository", "string", "Optional owner/repo filter"),
                ],
                &[],
            ),
        ),
    ];

    if policy.allows(CapabilityTier::Orchestrate) {
        tools.push(tool_descriptor(
            "create_session",
            "[orchestrate] Spawn a new interactive terminal Session on a local or remote Host.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        "string",
                        "Target Host id (defaults to local mbp)",
                    ),
                    ("title", "string", "Optional Session title"),
                    (
                        "working_directory",
                        "string",
                        "Optional initial working directory",
                    ),
                    ("program", "string", "Optional executable to launch"),
                    ("args", "array", "Optional argument list for program"),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "dispatch_ticket",
            "[orchestrate] Prepare a fresh git worktree and launch a linked agent Session for an open Ticket.",
            json_object_schema(
                &[
                    ("ticket_id", "string", "Canonical Ticket id (e.g. owner/repo#18)"),
                    ("host_id", "string", "Optional target Host id"),
                    ("agent", "string", "Optional agent CLI command (e.g. agy, claude, codex)"),
                ],
                &["ticket_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "send_keys",
            "[orchestrate] Send keystrokes or pasted text to a target Session's terminal PTY.",
            json_object_schema(
                &[
                    ("session_id", "integer", "Target Session numeric id"),
                    ("text", "string", "Text payload to send"),
                    (
                        "enter",
                        "boolean",
                        "Append carriage return (Enter) after text",
                    ),
                    (
                        "bracketed_paste",
                        "boolean",
                        "Encode text using bracketed paste when supported",
                    ),
                ],
                &["session_id", "text"],
            ),
        ));
    }

    let mut result = BTreeMap::new();
    result.insert("tools".into(), JsonValue::Array(tools));
    JsonValue::Object(result)
}

fn tool_descriptor(name: &str, description: &str, input_schema: JsonValue) -> JsonValue {
    let mut tool = BTreeMap::new();
    tool.insert("name".into(), JsonValue::String(name.into()));
    tool.insert("description".into(), JsonValue::String(description.into()));
    tool.insert("inputSchema".into(), input_schema);
    JsonValue::Object(tool)
}

fn json_object_schema(properties: &[(&str, &str, &str)], required: &[&str]) -> JsonValue {
    let mut props_map = BTreeMap::new();
    for (prop_name, prop_type, description) in properties {
        let mut prop = BTreeMap::new();
        prop.insert("type".into(), JsonValue::String((*prop_type).into()));
        prop.insert(
            "description".into(),
            JsonValue::String((*description).into()),
        );
        props_map.insert((*prop_name).to_string(), JsonValue::Object(prop));
    }
    let mut schema = BTreeMap::new();
    schema.insert("type".into(), JsonValue::String("object".into()));
    schema.insert("properties".into(), JsonValue::Object(props_map));
    if !required.is_empty() {
        schema.insert(
            "required".into(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|name| JsonValue::String((*name).into()))
                    .collect(),
            ),
        );
    }
    schema.insert("additionalProperties".into(), JsonValue::Bool(false));
    JsonValue::Object(schema)
}

/// Compile-time gated in-memory `ControlServer` simulator (`PROG-039`, `PROG-045`).
#[cfg(any(test, feature = "sim"))]
pub struct SimControlServer {
    runtime: CockpitRuntime<SimSessionBackend, SimTerminalBackend>,
    buddies: BuddyStateController,
    theme_preset: ThemePreset,
    theme_colors: ThemeColors,
    wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    active_wasm_id: Option<String>,
    active_artifact: Option<ResolvedArtifact>,
    artifact_revision: u64,
    ticket_records: Vec<TicketRecord>,
}

#[cfg(any(test, feature = "sim"))]
impl SimControlServer {
    /// Creates a `SimControlServer` initialized with local Host `mbp` and one active shell Session.
    pub fn new_with_local_session() -> Result<Self, CoreError> {
        let size = TerminalSize::new(
            SIM_TERMINAL_COLS,
            SIM_TERMINAL_ROWS,
            SIM_CELL_WIDTH_PX,
            SIM_CELL_HEIGHT_PX,
        )?;
        let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
        let mut runtime = CockpitRuntime::new(
            local_host,
            SimSessionBackend::new(),
            size,
            |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
        );
        runtime.spawn_local_session("zsh".into(), Some("/tmp".into()))?;
        Ok(Self {
            runtime,
            buddies: BuddyStateController::new(),
            theme_preset: ThemePreset::Midnight,
            theme_colors: ThemeColors::default(),
            wasm_panels: BTreeMap::new(),
            active_wasm_id: None,
            active_artifact: None,
            artifact_revision: 0,
            ticket_records: Vec::new(),
        })
    }

    /// Returns a read-only reference to the simulated `CockpitRuntime`.
    pub fn runtime(&self) -> &CockpitRuntime<SimSessionBackend, SimTerminalBackend> {
        &self.runtime
    }

    /// Returns a mutable reference to the simulated `CockpitRuntime`.
    pub fn runtime_mut(&mut self) -> &mut CockpitRuntime<SimSessionBackend, SimTerminalBackend> {
        &mut self.runtime
    }

    /// Returns a read-only reference to the simulated `BuddyStateController`.
    pub fn buddies(&self) -> &BuddyStateController {
        &self.buddies
    }

    /// Returns the currently active `ThemeColors`.
    pub const fn theme_colors(&self) -> ThemeColors {
        self.theme_colors
    }

    /// Replaces the simulated open Ticket records and syncs them into `CockpitController`.
    pub fn set_tickets(&mut self, records: Vec<TicketRecord>) {
        self.ticket_records = records;
        self.sync_tickets();
    }

    fn sync_tickets(&mut self) {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        let grouped = group_tickets(
            &self.ticket_records,
            &linked,
            TicketFilter::AllWatchedRepos,
            None,
        );
        let domain_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|t| t.record.to_domain_ticket(t.state, t.linked_session_id))
            .collect();
        self.runtime.sync_tickets(domain_tickets);
    }
}

#[cfg(any(test, feature = "sim"))]
impl ControlServer for SimControlServer {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        match command {
            ControlCommand::ListPanels => Ok(serialize_panels_payload(
                self.runtime.controller().panels(),
                &self.wasm_panels,
                self.active_wasm_id.as_deref(),
            )),
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = ArtifactResolver::resolve_user_input(&target)?;
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| resolved.display_label());
                self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                self.active_artifact = Some(resolved);
                self.active_wasm_id = None;
                self.artifact_revision = self.artifact_revision.saturating_add(1);
                let mut out = BTreeMap::new();
                out.insert("opened".into(), JsonValue::Bool(true));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("target".into(), JsonValue::String(target));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert(
                    "revision".into(),
                    JsonValue::Integer(i64::try_from(self.artifact_revision).unwrap_or(i64::MAX)),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                let resolved = ArtifactResolver::resolve_target(
                    &ArtifactTarget::WasmModuleDirectory(path.clone()),
                )?;
                let display_title = title.unwrap_or_else(|| id.clone());
                let kind = resolved.kind();
                let entry = RegisteredWasmPanel {
                    id: id.clone(),
                    title: display_title.clone(),
                    path: path.clone(),
                    resolved: resolved.clone(),
                };
                self.wasm_panels.insert(id.clone(), entry);
                if open {
                    self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                    self.active_artifact = Some(resolved);
                    self.active_wasm_id = Some(id.clone());
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
                }
                let mut out = BTreeMap::new();
                out.insert("id".into(), JsonValue::String(id));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert("path".into(), JsonValue::String(path));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("opened".into(), JsonValue::Bool(open));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ReloadPanel { panel_id } => {
                let target_id = panel_id.unwrap_or_else(|| "artifact".into());
                if target_id == "tickets" {
                    self.sync_tickets();
                } else if let Some(registered) = self.wasm_panels.get(&target_id).cloned() {
                    let re_resolved = ArtifactResolver::resolve_target(
                        &ArtifactTarget::WasmModuleDirectory(registered.path.clone()),
                    )?;
                    self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                    self.active_artifact = Some(re_resolved);
                    self.active_wasm_id = Some(target_id.clone());
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
                } else if target_id == "artifact" {
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
                } else {
                    return Err(ControlError::ExecutionFailed(format!(
                        "unknown panel id `{target_id}`"
                    )));
                }
                let mut out = BTreeMap::new();
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("panel_id".into(), JsonValue::String(target_id));
                out.insert(
                    "revision".into(),
                    JsonValue::Integer(i64::try_from(self.artifact_revision).unwrap_or(i64::MAX)),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => apply_layout_to_runtime(
                &mut self.runtime,
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            ),
            ControlCommand::SetTheme { preset, overrides } => {
                if let Some(next_preset) = preset {
                    self.theme_preset = next_preset;
                    self.theme_colors = ThemeColors::from_preset(next_preset);
                }
                self.theme_colors = self.theme_colors.with_overrides(&overrides);
                let mut out = BTreeMap::new();
                out.insert(
                    "preset".into(),
                    JsonValue::String(self.theme_preset.as_str().into()),
                );
                out.insert("colors".into(), self.theme_colors.to_json());
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetBuddySprite { session_id, sprite } => apply_buddy_sprite_command(
                self.runtime.controller(),
                &mut self.buddies,
                session_id,
                sprite,
            ),
            ControlCommand::SetBuddyNote { session_id, note } => apply_buddy_note_command(
                self.runtime.controller(),
                &mut self.buddies,
                session_id,
                note,
            ),
            ControlCommand::ListSessions { host_id, status } => {
                let controller = self.runtime.controller();
                let active_id = controller.active_session_id();
                let projected = self.buddies.project_buddies(controller, 0);
                let sessions: Vec<JsonValue> = controller
                    .sessions()
                    .iter()
                    .filter(|s| host_id.as_ref().is_none_or(|h| &s.host_id == h))
                    .filter(|s| status.is_none_or(|st| s.status == st))
                    .map(|session| {
                        let view = projected.iter().find(|b| b.session_id == session.id);
                        serialize_session_payload(session, active_id, view)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("sessions".into(), JsonValue::Array(sessions));
                out.insert(
                    "active_session_id".into(),
                    match active_id {
                        Some(id) => session_id_to_json(id),
                        None => JsonValue::Null,
                    },
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::GetSessionStatus { session_id } => {
                let controller = self.runtime.controller();
                let session = controller
                    .session(session_id)
                    .ok_or(CoreError::UnknownSession(session_id))?;
                let projected = self.buddies.project_buddies(controller, 0);
                let view = projected.iter().find(|b| b.session_id == session_id);
                Ok(serialize_session_payload(
                    session,
                    controller.active_session_id(),
                    view,
                ))
            }
            ControlCommand::FocusSession { session_id } => {
                self.runtime.focus_session(session_id)?;
                let mut out = BTreeMap::new();
                out.insert("focused".into(), JsonValue::Bool(true));
                out.insert("active_session_id".into(), session_id_to_json(session_id));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListTickets { state, repository } => Ok(serialize_tickets_payload(
                self.runtime.controller().tickets(),
                state,
                repository.as_ref(),
            )),
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
            } => {
                let target_host = host_id.unwrap_or_else(|| HostId::new("mbp"));
                let session_title = title.unwrap_or_else(|| format!("{target_host} session"));
                let session_id = self.runtime.spawn_session(
                    &target_host,
                    session_title.clone(),
                    program,
                    args,
                    working_directory.clone(),
                )?;
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert("host_id".into(), JsonValue::String(target_host.to_string()));
                out.insert("title".into(), JsonValue::String(session_title));
                out.insert(
                    "working_directory".into(),
                    match working_directory {
                        Some(dir) => JsonValue::String(dir),
                        None => JsonValue::Null,
                    },
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                let record = self
                    .ticket_records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id)
                    .cloned()
                    .ok_or_else(|| CoreError::UnknownTicket(ticket_id.clone()))?;
                let target_host = host_id.unwrap_or_else(|| HostId::new(DEFAULT_DISPATCH_HOST));
                let target_agent = agent.unwrap_or_else(|| DEFAULT_DISPATCH_AGENT.to_string());
                let plan = plan_worktree_dispatch(&DispatchRequest {
                    ticket: record,
                    host_id: target_host.clone(),
                    repo_root: format!("/tmp/{}", ticket_id.as_str().replace(['/', '#'], "-")),
                    agent_command: target_agent,
                })?;
                let session_id = self.runtime.spawn_session(
                    &target_host,
                    plan.session_title.clone(),
                    Some(plan.agent_command.clone()),
                    Vec::new(),
                    Some(plan.worktree_path.clone()),
                )?;
                self.runtime.link_session_to_ticket(
                    session_id,
                    plan.ticket_id.clone(),
                    Some(plan.buddy_note.clone()),
                )?;
                self.sync_tickets();
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert(
                    "ticket_id".into(),
                    JsonValue::String(plan.ticket_id.as_str().into()),
                );
                out.insert("host_id".into(), JsonValue::String(target_host.to_string()));
                out.insert("branch".into(), JsonValue::String(plan.branch_name));
                out.insert(
                    "worktree_path".into(),
                    JsonValue::String(plan.worktree_path),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SendKeys {
                session_id,
                text,
                enter,
                bracketed_paste,
            } => {
                let sent_bytes = if bracketed_paste {
                    let mut count = self.runtime.send_paste_to_session(session_id, &text)?;
                    if enter {
                        self.runtime.send_raw_input(session_id, b"\r")?;
                        count = count.saturating_add(1);
                    }
                    count
                } else {
                    let mut payload = text.into_bytes();
                    if enter {
                        payload.push(b'\r');
                    }
                    let count = payload.len();
                    self.runtime.send_raw_input(session_id, &payload)?;
                    count
                };
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert(
                    "sent_bytes".into(),
                    JsonValue::Integer(i64::try_from(sent_bytes).unwrap_or(i64::MAX)),
                );
                Ok(JsonValue::Object(out))
            }
        }
    }
}
