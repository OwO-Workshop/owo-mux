use std::collections::BTreeMap;
use std::fmt;

use crate::buddies::MAX_CUSTOM_SPRITE_DIM;
use crate::control::{ControlError, MAX_CONTROL_MESSAGE_BYTES};

/// Maximum JSON nesting depth allowed while parsing untrusted requests so stack overflow is impossible.
pub const MAX_JSON_DEPTH: usize = 64;
/// Number of RGBA channels per pixel in custom Buddy sprite grids.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Maximum decoded RGBA byte count for a custom Buddy sprite (`128 * 128 * 4`).
pub const MAX_CUSTOM_SPRITE_RGBA_BYTES: usize =
    (MAX_CUSTOM_SPRITE_DIM as usize) * (MAX_CUSTOM_SPRITE_DIM as usize) * RGBA_BYTES_PER_PIXEL;
/// Maximum base64 padding bytes per 4-character quartet that may be discarded after length estimation.
const MAX_BASE64_PADDING_BYTES: usize = 2;
/// Base64 sextet offset for lowercase ASCII letters (`a`..=`z`, values 26..=51).
const BASE64_LOWERCASE_OFFSET: u8 = 26;
/// Base64 sextet offset for ASCII digits (`0`..=`9`, values 52..=61).
const BASE64_DIGIT_OFFSET: u8 = 52;
/// Base64 sextet value for `'+'`.
const BASE64_PLUS_VALUE: u8 = 62;
/// Base64 sextet value for `'/'`.
const BASE64_SLASH_VALUE: u8 = 63;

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

    /// Returns a finite `f64` when this value is a `JsonValue::Float` or `JsonValue::Integer`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(num) if num.is_finite() => Some(*num),
            Self::Integer(num) => Some(*num as f64),
            _ => None,
        }
    }

    /// Serializes this value into compact, single-line RFC 8259 JSON safe for newline-delimited framing.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    /// Appends the compact RFC 8259 JSON representation of `self` to `out`.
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

/// Appends `text` wrapped in JSON double quotes with RFC 8259 control and quote escapes.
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

/// Recursive-descent RFC 8259 byte cursor enforcing `MAX_JSON_DEPTH`.
struct JsonParser<'a> {
    /// Raw UTF-8 input buffer being parsed.
    bytes: &'a [u8],
    /// Current byte offset within `bytes`.
    pos: usize,
}

impl<'a> JsonParser<'a> {
    /// Builds a `ControlError::ParseError` annotated with the current byte offset.
    fn error(&self, message: impl Into<String>) -> ControlError {
        ControlError::ParseError(format!("{} (byte {})", message.into(), self.pos))
    }

    /// Returns the byte at `self.pos` without advancing, or `None` at EOF.
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Advances past RFC 8259 ASCII whitespace bytes (` `, `\t`, `\r`, `\n`).
    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Parses one JSON value at nesting `depth`, failing if `depth >= MAX_JSON_DEPTH`.
    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, ControlError> {
        self.skip_whitespace();
        let Some(byte) = self.peek() else {
            return Err(self.error("unexpected end of JSON input"));
        };
        match byte {
            b'{' => {
                if depth >= MAX_JSON_DEPTH {
                    return Err(self.error("maximum JSON nesting depth exceeded"));
                }
                self.parse_object(depth + 1)
            }
            b'[' => {
                if depth >= MAX_JSON_DEPTH {
                    return Err(self.error("maximum JSON nesting depth exceeded"));
                }
                self.parse_array(depth + 1)
            }
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(self.error(format!("unexpected token byte 0x{byte:02x}"))),
        }
    }

    /// Consumes exact literal token `expected` and yields `value`, or fails with `ParseError`.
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

    /// Parses a `{ ... }` JSON object at nesting `depth`.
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

    /// Parses a `[ ... ]` JSON array at nesting `depth`.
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

    /// Parses a quoted JSON string including `\uXXXX` surrogate pairs.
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

    /// Parses four ASCII hex digits following `\u` into a UTF-16 code unit.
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

    /// Parses a JSON number into `JsonValue::Integer` when exact `i64`, otherwise finite `JsonValue::Float`.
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
    decode_base64_bounded(input, MAX_CUSTOM_SPRITE_RGBA_BYTES, true).map_err(|message| {
        ControlError::InvalidParams {
            tool: "set_buddy_sprite".into(),
            message,
        }
    })
}

/// Shared bounded RFC 4648 base64 decoder reused by sprite JSON parsing and OSC 52 sim decoding (RULE-027).
pub(crate) fn decode_base64_bounded(
    input: &str,
    max_bytes: usize,
    require_strict_padding: bool,
) -> Result<Vec<u8>, String> {
    let max_encoded_chars = max_bytes
        .div_ceil(3)
        .checked_mul(4)
        .ok_or_else(|| format!("base64 payload exceeds maximum {max_bytes} bytes"))?;

    let mut clean: Vec<u8> = Vec::new();
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if clean.len() >= max_encoded_chars {
            return Err(format!("base64 payload exceeds maximum {max_bytes} bytes"));
        }
        clean.push(byte);
    }

    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if require_strict_padding && !clean.len().is_multiple_of(4) {
        return Err("base64 string length must be a multiple of 4".into());
    }
    if clean.len() % 4 == 1 {
        return Err("invalid base64 length".into());
    }

    let estimated_len = (clean.len() / 4)
        .checked_mul(3)
        .and_then(|base| base.checked_add(MAX_BASE64_PADDING_BYTES))
        .ok_or_else(|| format!("base64 payload exceeds maximum {max_bytes} bytes"))?;
    let mut out = Vec::with_capacity(estimated_len.min(max_bytes));

    let mut index = 0;
    while index < clean.len() {
        let remaining = clean.len() - index;
        let first_sextet = decode_base64_sextet(clean[index])?;
        let second_byte = clean
            .get(index + 1)
            .copied()
            .ok_or_else(|| "invalid base64 length".to_string())?;
        let second_sextet = decode_base64_sextet(second_byte)?;
        let third_byte = clean.get(index + 2).copied();
        let fourth_byte = clean.get(index + 3).copied();

        // Reject truncated padded quartets such as "AA=" (3 chars ending in a single '=').
        if third_byte == Some(b'=') && fourth_byte.is_none() {
            return Err("invalid base64 padding sequence".into());
        }
        let third_is_pad = matches!(third_byte, None | Some(b'='));
        let fourth_is_pad = matches!(fourth_byte, None | Some(b'='));

        if (third_is_pad || fourth_is_pad) && remaining > 4 {
            return Err("unexpected '=' padding before final base64 quartet".into());
        }
        if third_is_pad && !fourth_is_pad {
            return Err("invalid base64 padding sequence".into());
        }

        let third_sextet = match third_byte {
            None | Some(b'=') => 0,
            Some(byte) => decode_base64_sextet(byte)?,
        };
        let fourth_sextet = match fourth_byte {
            None | Some(b'=') => 0,
            Some(byte) => decode_base64_sextet(byte)?,
        };

        out.push((first_sextet << 2) | (second_sextet >> 4));
        if !third_is_pad {
            out.push((second_sextet << 4) | (third_sextet >> 2));
        }
        if !fourth_is_pad {
            out.push((third_sextet << 6) | fourth_sextet);
        }
        if out.len() > max_bytes {
            return Err(format!("decoded payload exceeds maximum {max_bytes} bytes"));
        }
        index += 4;
    }
    Ok(out)
}

/// Standard RFC 4648 base64 encoding alphabet.
const BASE64_ENCODE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `input` bytes into standard padded RFC 4648 base64 (`RULE-027`).
pub fn encode_base64(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let triple = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(BASE64_ENCODE_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ENCODE_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        out.push(BASE64_ENCODE_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        out.push(BASE64_ENCODE_ALPHABET[(triple & 0x3F) as usize] as char);
    }
    match remainder {
        [a] => {
            let triple = u32::from(*a) << 16;
            out.push(BASE64_ENCODE_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
            out.push(BASE64_ENCODE_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let triple = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(BASE64_ENCODE_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
            out.push(BASE64_ENCODE_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
            out.push(BASE64_ENCODE_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Decodes one standard RFC 4648 base64 character into its 6-bit value.
fn decode_base64_sextet(byte: u8) -> Result<u8, String> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + BASE64_LOWERCASE_OFFSET),
        b'0'..=b'9' => Ok(byte - b'0' + BASE64_DIGIT_OFFSET),
        b'+' => Ok(BASE64_PLUS_VALUE),
        b'/' => Ok(BASE64_SLASH_VALUE),
        _ => Err(format!("invalid base64 character 0x{byte:02x}")),
    }
}
