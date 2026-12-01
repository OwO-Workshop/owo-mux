use std::fmt;
use std::path::PathBuf;

/// ASCII Escape byte (`ESC`, 0x1B) used for CSI, SS3, and Meta prefixes.
const ASCII_ESC: u8 = 0x1B;
/// ASCII Delete byte (`DEL`, 0x7F) sent by macOS Backspace in terminals.
const ASCII_DEL: u8 = 0x7F;
/// Start marker for DECSET 2004 bracketed paste payloads.
const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
/// End marker for DECSET 2004 bracketed paste payloads.
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";
/// 7-bit CSI bracketed-paste terminator stripped from clipboard payloads to prevent breakout.
const BRACKETED_PASTE_END_7BIT: &str = "\x1b[201~";
/// 8-bit CSI (`U+009B`) bracketed-paste terminator stripped alongside the 7-bit form.
const BRACKETED_PASTE_END_8BIT: &str = "\u{9b}201~";

/// Modifier flags held during a keyboard event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    /// Whether the Control (`Ctrl`) modifier was held.
    pub control: bool,
    /// Whether the Alt / Option (`Meta`) modifier was held.
    pub alt: bool,
    /// Whether the Shift modifier was held.
    pub shift: bool,
    /// Whether the macOS Command (`Cmd` / Super) platform modifier was held.
    pub platform: bool,
}

impl KeyModifiers {
    /// Returns the xterm CSI modifier parameter (`1 + shift + 2*alt + 4*ctrl`), or `None` when unmodified.
    fn xterm_parameter(self) -> Option<u8> {
        let mut bits: u8 = 0;
        if self.shift {
            bits |= 1;
        }
        if self.alt {
            bits |= 2;
        }
        if self.control {
            bits |= 4;
        }
        if bits == 0 { None } else { Some(bits + 1) }
    }
}

/// Platform-neutral keyboard press passed to the VT key encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalKeyInput {
    /// Normalized lowercase GPUI/CLI key identifier (e.g., `"a"`, `"enter"`, `"up"`, `"f5"`).
    pub key: String,
    /// Optional composed text emitted by the OS keyboard layout for printable keys.
    pub key_char: Option<String>,
    /// Active modifier flags held when the key was pressed.
    pub modifiers: KeyModifiers,
}

/// Translates a keyboard press into VT escape bytes for the active PTY, or `None` for host-only shortcuts.
pub fn encode_key_input(
    input: &TerminalKeyInput,
    application_cursor_keys: bool,
) -> Option<Vec<u8>> {
    // Command shortcuts belong to Code Buddy itself and never leak into the terminal PTY.
    if input.modifiers.platform {
        return None;
    }

    let key = input.key.as_str();

    if input.modifiers.control
        && let Some(ctrl_bytes) = encode_control_key(key)
    {
        return Some(if input.modifiers.alt {
            let mut prefixed = vec![ASCII_ESC];
            prefixed.extend_from_slice(&ctrl_bytes);
            prefixed
        } else {
            ctrl_bytes
        });
    }

    match key {
        "enter" => Some(if input.modifiers.alt {
            b"\x1b\r".to_vec()
        } else if input.modifiers.shift {
            b"\n".to_vec()
        } else {
            b"\r".to_vec()
        }),
        "backspace" => Some(if input.modifiers.alt {
            vec![ASCII_ESC, ASCII_DEL]
        } else {
            vec![ASCII_DEL]
        }),
        "tab" => Some(if input.modifiers.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        "escape" => Some(vec![ASCII_ESC]),
        "space" => Some(if input.modifiers.alt {
            b"\x1b ".to_vec()
        } else {
            b" ".to_vec()
        }),
        "up" => Some(encode_cursor_key(
            b'A',
            input.modifiers,
            application_cursor_keys,
        )),
        "down" => Some(encode_cursor_key(
            b'B',
            input.modifiers,
            application_cursor_keys,
        )),
        "right" => Some(encode_cursor_key(
            b'C',
            input.modifiers,
            application_cursor_keys,
        )),
        "left" => Some(encode_cursor_key(
            b'D',
            input.modifiers,
            application_cursor_keys,
        )),
        "home" => Some(encode_cursor_key(
            b'H',
            input.modifiers,
            application_cursor_keys,
        )),
        "end" => Some(encode_cursor_key(
            b'F',
            input.modifiers,
            application_cursor_keys,
        )),
        "insert" => Some(encode_tilde_key(2, input.modifiers)),
        "delete" => Some(encode_tilde_key(3, input.modifiers)),
        "pageup" => Some(encode_tilde_key(5, input.modifiers)),
        "pagedown" => Some(encode_tilde_key(6, input.modifiers)),
        "f1" => Some(encode_cursor_key(b'P', input.modifiers, true)),
        "f2" => Some(encode_cursor_key(b'Q', input.modifiers, true)),
        "f3" => Some(encode_cursor_key(b'R', input.modifiers, true)),
        "f4" => Some(encode_cursor_key(b'S', input.modifiers, true)),
        "f5" => Some(encode_tilde_key(15, input.modifiers)),
        "f6" => Some(encode_tilde_key(17, input.modifiers)),
        "f7" => Some(encode_tilde_key(18, input.modifiers)),
        "f8" => Some(encode_tilde_key(19, input.modifiers)),
        "f9" => Some(encode_tilde_key(20, input.modifiers)),
        "f10" => Some(encode_tilde_key(21, input.modifiers)),
        "f11" => Some(encode_tilde_key(23, input.modifiers)),
        "f12" => Some(encode_tilde_key(24, input.modifiers)),
        _ => {
            // Unrecognized Ctrl+<key> combinations must not drop Ctrl and type literal text.
            if input.modifiers.control {
                return None;
            }
            if input.modifiers.alt {
                // On macOS, Option+key populates `key_char` with composed symbols (like `∫` for
                // Option+b). Send ESC + the uncomposed key so Meta/readline chords work cleanly.
                let mut ch = (key.chars().count() == 1)
                    .then(|| key.chars().next())
                    .flatten()?;
                if input.modifiers.shift && ch.is_ascii_alphabetic() {
                    ch = ch.to_ascii_uppercase();
                }
                let mut bytes = Vec::with_capacity(1 + ch.len_utf8());
                bytes.push(ASCII_ESC);
                let mut utf8_buf = [0u8; 4];
                bytes.extend_from_slice(ch.encode_utf8(&mut utf8_buf).as_bytes());
                return Some(bytes);
            }
            let text = input
                .key_char
                .as_deref()
                .filter(|value| !value.is_empty())
                .or_else(|| (key.chars().count() == 1).then_some(key))?;
            Some(text.as_bytes().to_vec())
        }
    }
}

/// Encodes clipboard text for terminal pasting, normalizing line endings and wrapping in bracketed paste when active.
pub fn encode_paste_bytes(text: &str, bracketed_paste: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed_paste {
        return normalized.into_bytes();
    }

    // Loop until fixed point so nested payloads like `\x1b[20\x1b[201~1~` cannot reassemble into a live terminator.
    let mut sanitized = normalized;
    loop {
        let next = sanitized
            .replace(BRACKETED_PASTE_END_7BIT, "")
            .replace(BRACKETED_PASTE_END_8BIT, "");
        if next.len() == sanitized.len() {
            break;
        }
        sanitized = next;
    }

    let mut output = Vec::with_capacity(
        BRACKETED_PASTE_START.len() + sanitized.len() + BRACKETED_PASTE_END.len(),
    );
    output.extend_from_slice(BRACKETED_PASTE_START);
    output.extend_from_slice(sanitized.as_bytes());
    output.extend_from_slice(BRACKETED_PASTE_END);
    output
}

/// Typed validation errors returned when formatting filesystem paths for terminal pasting (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropPathError {
    /// A dropped path entry was empty.
    EmptyPath,
    /// A dropped path contained a NUL (`\0`) byte that cannot appear in POSIX paths.
    ContainsNulByte,
    /// A dropped path contained an ASCII control character (such as `\r`, `\n`, `\x03`, or `\x1b`) that could inject terminal control input.
    ContainsControlChar,
    /// A dropped path contained non-UTF-8 bytes that cannot be represented losslessly as terminal text.
    NonUtf8Path,
}

impl fmt::Display for DropPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => write!(f, "dropped path cannot be empty"),
            Self::ContainsNulByte => write!(f, "dropped path contains an invalid NUL byte"),
            Self::ContainsControlChar => {
                write!(f, "dropped path contains an unsafe ASCII control character")
            }
            Self::NonUtf8Path => write!(f, "dropped path contains non-UTF-8 bytes"),
        }
    }
}

impl std::error::Error for DropPathError {}

/// Wraps `input` in POSIX single quotes (`'...'`), escaping embedded single quotes safely (`RULE-027`).
pub fn shell_single_quote(input: &str) -> String {
    let mut quoted = String::with_capacity(input.len() + 2);
    quoted.push('\'');
    for ch in input.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Formats a single path string for safe POSIX shell pasting: leaves `[A-Za-z0-9_./:@%+=,-]+`
/// unquoted, POSIX single-quotes anything else, and rejects empty strings, NUL bytes, or ASCII control bytes.
pub fn format_shell_path(raw: &str) -> Result<String, DropPathError> {
    if raw.is_empty() {
        return Err(DropPathError::EmptyPath);
    }
    if raw.as_bytes().contains(&0) {
        return Err(DropPathError::ContainsNulByte);
    }
    if raw.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(DropPathError::ContainsControlChar);
    }
    if raw.bytes().all(is_safe_unquoted_shell_path_byte) {
        Ok(raw.to_string())
    } else {
        Ok(shell_single_quote(raw))
    }
}

/// Formats zero or more filesystem paths into a space-joined POSIX shell string suitable for terminal pasting.
pub fn format_dropped_paths(paths: &[PathBuf]) -> Result<String, DropPathError> {
    let mut formatted = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = path.to_str().ok_or(DropPathError::NonUtf8Path)?;
        formatted.push(format_shell_path(raw)?);
    }
    Ok(formatted.join(" "))
}

/// Returns `true` for ASCII bytes matching `[A-Za-z0-9_./:@%+=,-]` that need no shell quoting.
fn is_safe_unquoted_shell_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'_' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b'=' | b',' | b'-'
        )
}

/// Maps a key name pressed with `Ctrl` to its ASCII C0/DEL control byte, returning `None` for unrecognized combinations.
fn encode_control_key(key: &str) -> Option<Vec<u8>> {
    match key {
        "space" | "@" | "2" => Some(vec![0x00]),
        "[" | "3" => Some(vec![ASCII_ESC]),
        "\\" | "4" => Some(vec![0x1C]),
        "]" | "5" => Some(vec![0x1D]),
        "^" | "6" => Some(vec![0x1E]),
        "_" | "/" | "7" | "-" => Some(vec![0x1F]),
        "?" | "8" => Some(vec![ASCII_DEL]),
        _ if key.len() == 1 => {
            let byte = key.as_bytes()[0].to_ascii_lowercase();
            if byte.is_ascii_lowercase() {
                Some(vec![byte - b'a' + 1])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Encodes an xterm CSI/SS3 cursor or F1-F4 key using DECCKM application prefix when unmodified or CSI `1;<mod>` when modified.
fn encode_cursor_key(code: u8, modifiers: KeyModifiers, application_cursor_keys: bool) -> Vec<u8> {
    if let Some(modifier_param) = modifiers.xterm_parameter() {
        return format!("\x1b[1;{modifier_param}{}", char::from(code)).into_bytes();
    }
    let prefix = if application_cursor_keys { b'O' } else { b'[' };
    vec![ASCII_ESC, prefix, code]
}

/// Encodes a VT tilde-terminated navigation or F5-F12 key (`\x1b[<code>~` or `\x1b[<code>;<mod>~`).
fn encode_tilde_key(code: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if let Some(modifier_param) = modifiers.xterm_parameter() {
        return format!("\x1b[{code};{modifier_param}~").into_bytes();
    }
    format!("\x1b[{code}~").into_bytes()
}
