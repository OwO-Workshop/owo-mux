use std::fmt;
use std::path::PathBuf;

use crate::prompt_edit::plan_logical_line_click_bytes;
use crate::selection::TerminalCellPoint;
use crate::terminal::TerminalSnapshot;

/// ASCII Control-A (`SOH`, `0x01`): readline/Emacs move cursor to start of line (`Cmd+Left`).
const ASCII_CTRL_A: u8 = 0x01;
/// ASCII Control-E (`ENQ`, `0x05`): readline/Emacs move cursor to end of line (`Cmd+Right`).
const ASCII_CTRL_E: u8 = 0x05;
/// ASCII Control-K (`VT`, `0x0B`): readline/Emacs kill from cursor to end of line (`Cmd+Delete`).
const ASCII_CTRL_K: u8 = 0x0B;
/// ASCII Control-U (`NAK`, `0x15`): readline/Emacs kill from cursor to start of line (`Cmd+Backspace`).
const ASCII_CTRL_U: u8 = 0x15;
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
/// xterm mouse button code for the primary (left) pointer button.
const MOUSE_BUTTON_LEFT: u8 = 0;
/// xterm mouse button code for the middle pointer button.
const MOUSE_BUTTON_MIDDLE: u8 = 1;
/// xterm mouse button code for the secondary (right) pointer button.
const MOUSE_BUTTON_RIGHT: u8 = 2;
/// xterm mouse button code indicating button release (X10) or unpressed hover motion (1003).
const MOUSE_BUTTON_RELEASE_OR_NONE: u8 = 3;
/// xterm mouse button code for wheel-up scrolling (`64`).
const MOUSE_BUTTON_SCROLL_UP: u8 = 64;
/// xterm mouse button code for wheel-down scrolling (`65`).
const MOUSE_BUTTON_SCROLL_DOWN: u8 = 65;
/// xterm mouse bitmask flag set on pointer motion reports (`1002`/`1003`).
const MOUSE_FLAG_MOTION: u8 = 32;
/// xterm mouse modifier bitmask flag for Shift.
const MOUSE_MOD_SHIFT: u8 = 4;
/// xterm mouse modifier bitmask flag for Alt/Meta.
const MOUSE_MOD_ALT: u8 = 8;
/// xterm mouse modifier bitmask flag for Control.
const MOUSE_MOD_CTRL: u8 = 16;
/// Byte offset added to X10 button and 1-based cell coordinates (`0x20` = ASCII space).
const X10_BYTE_OFFSET: u8 = 32;
/// Maximum 1-based cell coordinate representable in legacy 6-byte X10 mouse reports (`223 + 32 = 255`).
const MAX_X10_MOUSE_COORDINATE: u32 = 223;
/// Maximum Up/Down arrow steps emitted per scroll wheel event under `DECSET 1007` (`ALT_SCROLL`):
/// 64 lines covers a full viewport page scroll while preventing fast trackpad flicks from flooding the PTY.
pub const MAX_ALT_SCROLL_STEPS: usize = 64;
/// Maximum Left/Right arrow steps synthesized for a single click-to-position cursor gesture:
/// 512 arrows covers multi-line wrapped commands while bounding worst-case PTY bursts per issue #47.
pub const MAX_CLICK_CURSOR_ARROW_STEPS: usize = 512;
/// Kitty Keyboard Protocol flag: disambiguate escape codes (bit 0).
pub const KITTY_FLAG_DISAMBIGUATE: u8 = 0b0_0001;
/// Kitty Keyboard Protocol flag: report repeat and release event types (bit 1).
pub const KITTY_FLAG_REPORT_EVENTS: u8 = 0b0_0010;
/// Kitty Keyboard Protocol flag: report all keys as CSI escape codes (bit 3).
pub const KITTY_FLAG_REPORT_ALL_KEYS: u8 = 0b0_1000;
/// 5-bit mask covering all defined Kitty Keyboard Protocol progressive-enhancement flags.
pub const KITTY_FLAGS_MASK: u8 = 0b1_1111;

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

/// Key lifecycle action for VT and Kitty Keyboard Protocol encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalKeyAction {
    /// Initial key press.
    #[default]
    Press,
    /// OS key-repeat event while a key is held down.
    Repeat,
    /// Key release event (emitted only when Kitty `REPORT_EVENTS` is active).
    Release,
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

/// Keyboard event extending `TerminalKeyInput` with press/repeat/release lifecycle,
/// IME composition state, and unshifted layout codepoint for Kitty Keyboard Protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalKeyEvent {
    /// Key identifier, composed text, and modifier flags.
    pub input: TerminalKeyInput,
    /// Key lifecycle action (defaults to `TerminalKeyAction::Press`).
    pub action: TerminalKeyAction,
    /// `true` while an IME composition session owns the keystroke (produces no PTY bytes).
    pub composing: bool,
    /// Unshifted base Unicode scalar for the physical key when shifted/alternate text differs.
    pub unshifted_codepoint: Option<char>,
}

impl TerminalKeyEvent {
    /// Constructs a non-composing `Press` event from `input`.
    pub fn from_input(input: TerminalKeyInput) -> Self {
        Self {
            input,
            action: TerminalKeyAction::Press,
            composing: false,
            unshifted_codepoint: None,
        }
    }

    /// Sets the key lifecycle action (`Press`, `Repeat`, or `Release`).
    pub const fn with_action(mut self, action: TerminalKeyAction) -> Self {
        self.action = action;
        self
    }

    /// Marks whether an IME composition session is currently active.
    pub const fn with_composing(mut self, composing: bool) -> Self {
        self.composing = composing;
        self
    }

    /// Sets the unshifted base Unicode scalar for the physical key.
    pub const fn with_unshifted_codepoint(mut self, unshifted_codepoint: Option<char>) -> Self {
        self.unshifted_codepoint = unshifted_codepoint;
        self
    }
}

/// Translates a keyboard press into VT escape bytes for the active PTY, or `None` for host-only shortcuts.
///
/// Delegates to `encode_key_input_with_options` with `option_as_alt = true`.
pub fn encode_key_input(
    input: &TerminalKeyInput,
    application_cursor_keys: bool,
) -> Option<Vec<u8>> {
    encode_key_input_with_options(input, application_cursor_keys, true)
}

/// Translates a keyboard press into VT escape bytes for the active PTY, controlling whether
/// macOS Option (`alt`) emits Meta/ESC chords (`option_as_alt = true`) or passes composed characters (`false`).
pub fn encode_key_input_with_options(
    input: &TerminalKeyInput,
    application_cursor_keys: bool,
    option_as_alt: bool,
) -> Option<Vec<u8>> {
    // Command shortcuts belong to OwO Mux itself and never leak into the terminal PTY.
    if input.modifiers.platform {
        return None;
    }

    let key = input.key.as_str();
    let effective_alt = input.modifiers.alt && option_as_alt;
    let effective_modifiers = KeyModifiers {
        alt: effective_alt,
        ..input.modifiers
    };

    if input.modifiers.control
        && let Some(ctrl_bytes) = encode_control_key(key)
    {
        return Some(if effective_alt {
            let mut prefixed = vec![ASCII_ESC];
            prefixed.extend_from_slice(&ctrl_bytes);
            prefixed
        } else {
            ctrl_bytes
        });
    }

    match key {
        "enter" => Some(if input.modifiers.control {
            encode_csi_u_key(13, effective_modifiers, None)
        } else if effective_alt {
            b"\x1b\r".to_vec()
        } else if input.modifiers.shift {
            b"\n".to_vec()
        } else {
            b"\r".to_vec()
        }),
        "backspace" => Some(if input.modifiers.control {
            encode_csi_u_key(127, effective_modifiers, None)
        } else if effective_alt {
            vec![ASCII_ESC, ASCII_DEL]
        } else {
            vec![ASCII_DEL]
        }),
        "tab" => Some(if input.modifiers.control {
            encode_csi_u_key(9, effective_modifiers, None)
        } else if input.modifiers.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        "escape" => Some(if input.modifiers.control {
            encode_csi_u_key(27, effective_modifiers, None)
        } else {
            vec![ASCII_ESC]
        }),
        "space" => {
            if effective_alt {
                Some(b"\x1b ".to_vec())
            } else if input.modifiers.alt
                && !option_as_alt
                && let Some(composed) = input.key_char.as_deref().filter(|v| !v.is_empty())
            {
                Some(composed.as_bytes().to_vec())
            } else {
                Some(b" ".to_vec())
            }
        }
        _ => {
            if let Some(bytes) =
                encode_special_nav_key(key, effective_modifiers, application_cursor_keys, None)
            {
                return Some(bytes);
            }
            // Unrecognized Ctrl+<key> combinations must not drop Ctrl and type literal text.
            if input.modifiers.control {
                return None;
            }
            if effective_alt {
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
            if input.modifiers.alt && !option_as_alt {
                return input
                    .key_char
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .map(|value| value.as_bytes().to_vec());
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

/// Pure-Rust fallback encoder for `TerminalKeyEvent` honoring DECCKM, `option_as_alt`,
/// IME composition suppression, and Kitty Keyboard Protocol flags `DISAMBIGUATE`, `REPORT_EVENTS`,
/// and `REPORT_ALL_KEYS` (full Kitty KBP including alternate keys/text is delegated to `libghostty-vt`).
pub fn encode_key_event_with_options(
    event: &TerminalKeyEvent,
    application_cursor_keys: bool,
    option_as_alt: bool,
    kitty_flags: u8,
) -> Option<Vec<u8>> {
    if event.composing || event.input.modifiers.platform {
        return None;
    }

    let report_events = (kitty_flags & KITTY_FLAG_REPORT_EVENTS) != 0;
    if event.action == TerminalKeyAction::Release && !report_events {
        return None;
    }

    if (kitty_flags & KITTY_FLAGS_MASK) == 0 {
        return encode_key_input_with_options(&event.input, application_cursor_keys, option_as_alt);
    }

    let event_type = if report_events {
        match event.action {
            TerminalKeyAction::Press => None,
            TerminalKeyAction::Repeat => Some(2),
            TerminalKeyAction::Release => Some(3),
        }
    } else {
        None
    };

    let disambiguate = (kitty_flags & KITTY_FLAG_DISAMBIGUATE) != 0;
    let report_all = (kitty_flags & KITTY_FLAG_REPORT_ALL_KEYS) != 0;
    let effective_alt = event.input.modifiers.alt && option_as_alt;
    let effective_modifiers = KeyModifiers {
        alt: effective_alt,
        ..event.input.modifiers
    };
    let has_mods = effective_modifiers.xterm_parameter().is_some();
    let key = event.input.key.as_str();

    if let Some(bytes) = encode_special_nav_key(
        key,
        effective_modifiers,
        application_cursor_keys,
        event_type,
    ) {
        return Some(bytes);
    }

    match key {
        "escape" if disambiguate || report_all || has_mods => {
            return Some(encode_csi_u_key(27, effective_modifiers, event_type));
        }
        "enter" if report_all || (disambiguate && has_mods) => {
            return Some(encode_csi_u_key(13, effective_modifiers, event_type));
        }
        "tab" if report_all || (disambiguate && has_mods) => {
            return Some(encode_csi_u_key(9, effective_modifiers, event_type));
        }
        "backspace" if report_all || (disambiguate && has_mods) => {
            return Some(encode_csi_u_key(127, effective_modifiers, event_type));
        }
        "space"
            if report_all
                || (disambiguate && (effective_modifiers.control || effective_modifiers.alt)) =>
        {
            return Some(encode_csi_u_key(32, effective_modifiers, event_type));
        }
        _ if !(event.input.modifiers.alt && !option_as_alt) => {
            let base_char = event.unshifted_codepoint.or_else(|| {
                (key.chars().count() == 1)
                    .then(|| key.chars().next())
                    .flatten()
            });
            if let Some(ch) = base_char
                && (report_all
                    || (disambiguate && (effective_modifiers.control || effective_modifiers.alt)))
            {
                let codepoint = u32::from(ch.to_ascii_lowercase());
                return Some(encode_csi_u_key(codepoint, effective_modifiers, event_type));
            }
        }
        _ => {}
    }

    if event.action == TerminalKeyAction::Release {
        return None;
    }
    encode_key_input_with_options(&event.input, application_cursor_keys, option_as_alt)
}

/// Encodes macOS primary-screen `Cmd` line-editing shortcuts into readline/Emacs control bytes.
///
/// Maps unmodified `Cmd+Backspace` → `0x15` (`Ctrl+U`), `Cmd+Delete` → `0x0B` (`Ctrl+K`),
/// `Cmd+Left` → `0x01` (`Ctrl+A`), and `Cmd+Right` → `0x05` (`Ctrl+E`) strictly when
/// `!active_screen_is_alternate`, returning `None` on alternate screens (such as `vim`/`less`)
/// or when extra modifiers are held.
pub fn encode_primary_screen_cmd_shortcut(
    input: &TerminalKeyInput,
    active_screen_is_alternate: bool,
) -> Option<Vec<u8>> {
    if active_screen_is_alternate
        || !input.modifiers.platform
        || input.modifiers.control
        || input.modifiers.alt
        || input.modifiers.shift
    {
        return None;
    }

    match input.key.as_str() {
        "backspace" => Some(vec![ASCII_CTRL_U]),
        "delete" => Some(vec![ASCII_CTRL_K]),
        "left" => Some(vec![ASCII_CTRL_A]),
        "right" => Some(vec![ASCII_CTRL_E]),
        _ => None,
    }
}

/// Returns `true` when pasting `text` would run as typed lines (CR/LF outside bracketed paste) and should be confirmed first, matching Ghostty's `clipboard-paste-protection`.
pub fn is_unsafe_paste(text: &str, bracketed_paste: bool) -> bool {
    !bracketed_paste && text.contains(['\n', '\r'])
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
/// unquoted, POSIX single-quotes anything else, and rejects empty strings, NUL bytes, or Unicode control characters.
pub fn format_shell_path(raw: &str) -> Result<String, DropPathError> {
    if raw.is_empty() {
        return Err(DropPathError::EmptyPath);
    }
    if raw.as_bytes().contains(&0) {
        return Err(DropPathError::ContainsNulByte);
    }
    if raw.chars().any(char::is_control) {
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

/// Encodes cursor, navigation, and F1-F12 keys with optional Kitty `REPORT_EVENTS` suffix.
fn encode_special_nav_key(
    key: &str,
    modifiers: KeyModifiers,
    application_cursor_keys: bool,
    event_type: Option<u8>,
) -> Option<Vec<u8>> {
    match key {
        "up" => Some(encode_cursor_key(
            b'A',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "down" => Some(encode_cursor_key(
            b'B',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "right" => Some(encode_cursor_key(
            b'C',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "left" => Some(encode_cursor_key(
            b'D',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "home" => Some(encode_cursor_key(
            b'H',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "end" => Some(encode_cursor_key(
            b'F',
            modifiers,
            application_cursor_keys,
            event_type,
        )),
        "insert" => Some(encode_tilde_key(2, modifiers, event_type)),
        "delete" => Some(encode_tilde_key(3, modifiers, event_type)),
        "pageup" => Some(encode_tilde_key(5, modifiers, event_type)),
        "pagedown" => Some(encode_tilde_key(6, modifiers, event_type)),
        "f1" => Some(encode_cursor_key(b'P', modifiers, true, event_type)),
        "f2" => Some(encode_cursor_key(b'Q', modifiers, true, event_type)),
        "f3" => Some(encode_cursor_key(b'R', modifiers, true, event_type)),
        "f4" => Some(encode_cursor_key(b'S', modifiers, true, event_type)),
        "f5" => Some(encode_tilde_key(15, modifiers, event_type)),
        "f6" => Some(encode_tilde_key(17, modifiers, event_type)),
        "f7" => Some(encode_tilde_key(18, modifiers, event_type)),
        "f8" => Some(encode_tilde_key(19, modifiers, event_type)),
        "f9" => Some(encode_tilde_key(20, modifiers, event_type)),
        "f10" => Some(encode_tilde_key(21, modifiers, event_type)),
        "f11" => Some(encode_tilde_key(23, modifiers, event_type)),
        "f12" => Some(encode_tilde_key(24, modifiers, event_type)),
        _ => None,
    }
}

/// Encodes a Kitty CSI u sequence (`\x1b[<code>u`, `\x1b[<code>;<mod>u`, or `\x1b[<code>;<mod>:<event>u`).
fn encode_csi_u_key(codepoint: u32, modifiers: KeyModifiers, event_type: Option<u8>) -> Vec<u8> {
    if let Some(ev) = event_type {
        let mod_param = modifiers.xterm_parameter().unwrap_or(1);
        return format!("\x1b[{codepoint};{mod_param}:{ev}u").into_bytes();
    }
    if let Some(mod_param) = modifiers.xterm_parameter() {
        return format!("\x1b[{codepoint};{mod_param}u").into_bytes();
    }
    format!("\x1b[{codepoint}u").into_bytes()
}

/// Encodes an xterm CSI/SS3 cursor or F1-F4 key with optional Kitty `REPORT_EVENTS` suffix.
fn encode_cursor_key(
    code: u8,
    modifiers: KeyModifiers,
    application_cursor_keys: bool,
    event_type: Option<u8>,
) -> Vec<u8> {
    if let Some(ev) = event_type {
        let mod_param = modifiers.xterm_parameter().unwrap_or(1);
        return format!("\x1b[1;{mod_param}:{ev}{}", char::from(code)).into_bytes();
    }
    if let Some(modifier_param) = modifiers.xterm_parameter() {
        return format!("\x1b[1;{modifier_param}{}", char::from(code)).into_bytes();
    }
    let prefix = if application_cursor_keys { b'O' } else { b'[' };
    vec![ASCII_ESC, prefix, code]
}

/// Encodes a VT tilde-terminated navigation or F5-F12 key with optional Kitty `REPORT_EVENTS` suffix.
fn encode_tilde_key(code: u8, modifiers: KeyModifiers, event_type: Option<u8>) -> Vec<u8> {
    if let Some(ev) = event_type {
        let mod_param = modifiers.xterm_parameter().unwrap_or(1);
        return format!("\x1b[{code};{mod_param}:{ev}~").into_bytes();
    }
    if let Some(modifier_param) = modifiers.xterm_parameter() {
        return format!("\x1b[{code};{modifier_param}~").into_bytes();
    }
    format!("\x1b[{code}~").into_bytes()
}

/// Platform-neutral mouse action forwarded to terminal mouse reporting encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMouseAction {
    /// Mouse button or scroll wheel notch pressed.
    Press,
    /// Mouse button released.
    Release,
    /// Pointer moved while dragging (`1002`) or hovering (`1003`).
    Motion,
}

/// Platform-neutral mouse button or scroll-wheel identity for terminal mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMouseButton {
    /// Primary (left) button (xterm code `0`).
    Left,
    /// Middle button (xterm code `1`).
    Middle,
    /// Secondary (right) button (xterm code `2`).
    Right,
    /// Scroll wheel up notch (xterm code `64`).
    ScrollUp,
    /// Scroll wheel down notch (xterm code `65`).
    ScrollDown,
}

/// Active DECSET mouse tracking mode requested by a TUI application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalMouseTrackingMode {
    /// Mouse reporting disabled.
    #[default]
    None,
    /// `DECSET 9`: X10 compatibility mode (button presses only, no modifiers or releases).
    X10,
    /// `DECSET 1000`: VT200 normal tracking (button press/release and scroll wheel).
    Normal,
    /// `DECSET 1002`: Button-event tracking (press, release, scroll wheel, and button-held drag motion).
    ButtonEvent,
    /// `DECSET 1003`: Any-event tracking (press, release, scroll wheel, and all pointer motion).
    AnyEvent,
}

/// Coordinate wire format used by the pure-Rust mouse encoder (`X10` legacy vs `DECSET 1006` SGR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalMouseFormat {
    /// Default 6-byte binary encoding (`ESC [ M Cb Cx Cy`), supporting 1-based coords `1..=223`.
    #[default]
    X10,
    /// `DECSET 1006` SGR extended coordinate encoding (`ESC [ < Cb ; Cx ; Cy M/m`).
    Sgr,
}

/// Normalized terminal pointer or scroll-wheel event carrying both surface pixels and clamped cell coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalMouseEvent {
    /// Pointer action (`Press`, `Release`, or `Motion`).
    pub action: TerminalMouseAction,
    /// Active button or scroll notch, or `None` for unpressed hover motion (`DECSET 1003`).
    pub button: Option<TerminalMouseButton>,
    /// Keyboard modifiers held during the pointer event.
    pub modifiers: KeyModifiers,
    /// Surface-local x coordinate in logical pixels relative to the terminal canvas origin.
    pub surface_x_px: f32,
    /// Surface-local y coordinate in logical pixels relative to the terminal canvas origin.
    pub surface_y_px: f32,
    /// 0-based clamped terminal cell corresponding to `(surface_x_px, surface_y_px)`.
    pub cell: TerminalCellPoint,
    /// `true` while any pointer button is currently held down.
    pub any_button_pressed: bool,
}

/// Rendered terminal canvas dimensions in logical pixels passed to pixel-aware mouse encoders (`DECSET 1016`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalMouseSurface {
    /// Painted terminal canvas width in logical pixels (always >= 1).
    pub width_px: u32,
    /// Painted terminal canvas height in logical pixels (always >= 1).
    pub height_px: u32,
    /// Monospace cell advance width in logical pixels (always >= 1).
    pub cell_width_px: u32,
    /// Terminal row height in logical pixels (always >= 1).
    pub cell_height_px: u32,
    /// Horizontal inner canvas padding in logical pixels.
    pub padding_x_px: u32,
    /// Vertical inner canvas padding in logical pixels.
    pub padding_y_px: u32,
}

impl TerminalMouseSurface {
    /// Constructs a `TerminalMouseSurface` with identical horizontal and vertical inner padding.
    pub const fn with_uniform_padding(
        width_px: u32,
        height_px: u32,
        cell_width_px: u32,
        cell_height_px: u32,
        padding_px: u32,
    ) -> Self {
        Self {
            width_px,
            height_px,
            cell_width_px,
            cell_height_px,
            padding_x_px: padding_px,
            padding_y_px: padding_px,
        }
    }
}

/// Maps a non-wheel pointer button to its xterm base button code (`0`, `1`, `2`), or `3` when absent.
const fn xterm_pointer_button_code(button: Option<TerminalMouseButton>) -> u8 {
    match button {
        Some(TerminalMouseButton::Left) => MOUSE_BUTTON_LEFT,
        Some(TerminalMouseButton::Middle) => MOUSE_BUTTON_MIDDLE,
        Some(TerminalMouseButton::Right) => MOUSE_BUTTON_RIGHT,
        _ => MOUSE_BUTTON_RELEASE_OR_NONE,
    }
}

/// Encodes `event` into X10 or SGR 1006 VT mouse report bytes according to `tracking_mode` and `format`.
///
/// Returns an empty `Vec` when tracking is disabled, the active mode ignores the action/button,
/// or legacy X10 coordinates exceed `223`.
pub fn encode_mouse_event_pure(
    event: &TerminalMouseEvent,
    tracking_mode: TerminalMouseTrackingMode,
    format: TerminalMouseFormat,
) -> Vec<u8> {
    let is_wheel = matches!(
        event.button,
        Some(TerminalMouseButton::ScrollUp | TerminalMouseButton::ScrollDown)
    );

    match tracking_mode {
        TerminalMouseTrackingMode::None => return Vec::new(),
        TerminalMouseTrackingMode::X10 => {
            if event.action != TerminalMouseAction::Press || is_wheel {
                return Vec::new();
            }
        }
        TerminalMouseTrackingMode::Normal => {
            if event.action == TerminalMouseAction::Motion {
                return Vec::new();
            }
        }
        TerminalMouseTrackingMode::ButtonEvent => {
            if event.action == TerminalMouseAction::Motion && !event.any_button_pressed {
                return Vec::new();
            }
        }
        TerminalMouseTrackingMode::AnyEvent => {}
    }

    let mut cb: u8 = match event.action {
        TerminalMouseAction::Press => match event.button {
            Some(TerminalMouseButton::Left) => MOUSE_BUTTON_LEFT,
            Some(TerminalMouseButton::Middle) => MOUSE_BUTTON_MIDDLE,
            Some(TerminalMouseButton::Right) => MOUSE_BUTTON_RIGHT,
            Some(TerminalMouseButton::ScrollUp) => MOUSE_BUTTON_SCROLL_UP,
            Some(TerminalMouseButton::ScrollDown) => MOUSE_BUTTON_SCROLL_DOWN,
            None => return Vec::new(),
        },
        TerminalMouseAction::Release => {
            if is_wheel {
                return Vec::new();
            }
            match format {
                TerminalMouseFormat::Sgr => xterm_pointer_button_code(event.button),
                TerminalMouseFormat::X10 => MOUSE_BUTTON_RELEASE_OR_NONE,
            }
        }
        TerminalMouseAction::Motion => {
            if is_wheel {
                return Vec::new();
            }
            MOUSE_FLAG_MOTION | xterm_pointer_button_code(event.button)
        }
    };

    if tracking_mode != TerminalMouseTrackingMode::X10 {
        if event.modifiers.shift {
            cb |= MOUSE_MOD_SHIFT;
        }
        if event.modifiers.alt {
            cb |= MOUSE_MOD_ALT;
        }
        if event.modifiers.control {
            cb |= MOUSE_MOD_CTRL;
        }
    }

    let cx = u32::from(event.cell.col) + 1;
    let cy = u32::from(event.cell.row) + 1;

    match format {
        TerminalMouseFormat::Sgr => {
            let suffix = if event.action == TerminalMouseAction::Release {
                'm'
            } else {
                'M'
            };
            format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
        }
        TerminalMouseFormat::X10 => {
            if cx > MAX_X10_MOUSE_COORDINATE || cy > MAX_X10_MOUSE_COORDINATE {
                return Vec::new();
            }
            let Some(cb_byte) = cb.checked_add(X10_BYTE_OFFSET) else {
                return Vec::new();
            };
            let Ok(cx_byte) = u8::try_from(cx + u32::from(X10_BYTE_OFFSET)) else {
                return Vec::new();
            };
            let Ok(cy_byte) = u8::try_from(cy + u32::from(X10_BYTE_OFFSET)) else {
                return Vec::new();
            };
            vec![ASCII_ESC, b'[', b'M', cb_byte, cx_byte, cy_byte]
        }
    }
}

/// Repeats a 3-byte VT cursor arrow sequence (`ESC [ <code>` or `ESC O <code>`) `steps` times.
pub(crate) fn repeat_arrow_sequence(
    code: u8,
    steps: usize,
    application_cursor_keys: bool,
) -> Vec<u8> {
    let prefix = if application_cursor_keys { b'O' } else { b'[' };
    [ASCII_ESC, prefix, code].repeat(steps)
}

/// Encodes vertical scroll-wheel line deltas into Up/Down arrow sequences for `DECSET 1007` (`ALT_SCROLL`).
///
/// Positive `delta_lines` scrolls up (Up arrows); negative scrolls down (Down arrows),
/// respecting `DECCKM` (`application_cursor_keys`) and capped at `MAX_ALT_SCROLL_STEPS`.
pub fn encode_alt_scroll_bytes(delta_lines: isize, application_cursor_keys: bool) -> Vec<u8> {
    if delta_lines == 0 {
        return Vec::new();
    }
    let steps = delta_lines.unsigned_abs().min(MAX_ALT_SCROLL_STEPS);
    let code = if delta_lines > 0 { b'A' } else { b'B' };
    repeat_arrow_sequence(code, steps, application_cursor_keys)
}

/// Gesture that initiated a click-to-position cursor request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickCursorTrigger {
    /// Plain unmodified zero-drag single click (subject to OSC 133 / verified Layer 2 TUI prompt-box gating).
    PlainClick,
    /// Explicit `Option+Click` override across a detected prompt region or the cursor's active logical line.
    OptionClick,
}

/// Terminal state gates verified before synthesizing click-to-position cursor arrow sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClickCursorContext {
    /// Whether any DECSET mouse tracking mode (`9/1000/1002/1003`) is enabled.
    pub mouse_tracking_enabled: bool,
    /// Whether the alternate screen buffer (`47/1047/1049`) is active.
    pub active_screen_is_alternate: bool,
    /// Whether the viewport is pinned to the active area rather than scrolled into scrollback.
    pub viewport_is_active: bool,
    /// Whether `DECCKM` application cursor keys (`ESC O D` / `ESC O C`) are enabled.
    pub application_cursor_keys: bool,
    /// Whether the cursor has a pending wrap at the right margin (logically one cell past `cursor.col`).
    pub cursor_pending_wrap: bool,
}

/// Computes safe Left/Right arrow escape bytes to move the terminal cursor to `target` on the same logical line.
///
/// Enforces every hard safety gate (`mouse_tracking == false`, primary screen, active live viewport,
/// visible cursor, and same soft-wrapped logical line), counts wide glyphs as 1 grapheme step,
/// accounts for pending-wrap at the right margin, clamps to non-blank content and OSC 133 `Input`
/// prompt bounds when present, caps at `MAX_CLICK_CURSOR_ARROW_STEPS`, respects `DECCKM`, and
/// never emits Up/Down arrows.
pub fn plan_click_to_cursor_bytes(
    snapshot: &TerminalSnapshot,
    target: TerminalCellPoint,
    context: ClickCursorContext,
) -> Option<Vec<u8>> {
    plan_logical_line_click_bytes(snapshot, target, context)
}

/// Maximum interval in milliseconds between two plain `Cmd+O` presses to trigger voice dictation.
pub const CMD_O_DOUBLE_TAP_WINDOW_MS: u64 = 400;

/// Outcome returned by [`CmdODoubleTapDetector::record_key_down`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmdODoubleTapOutcome {
    /// Key event was not a plain `Cmd+O` press (or was an OS key repeat) and did not trigger dictation.
    Ignored,
    /// First plain `Cmd+O` tap was recorded; waiting for a second tap within the double-tap window.
    FirstTapArmed,
    /// Second plain `Cmd+O` tap landed within [`CMD_O_DOUBLE_TAP_WINDOW_MS`]; trigger Dictation drawer + voice toggle.
    Triggered,
}

/// Stateful chord detector for double-tapping plain `Cmd+O` (`⌘O ×2`) without single-`Cmd+O` misfires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CmdODoubleTapDetector {
    pending_tap_ms: Option<u64>,
}

impl CmdODoubleTapDetector {
    /// Returns `true` when `(key, modifiers)` is an unmodified plain `Cmd+O` chord.
    pub fn is_plain_cmd_o(key: &str, modifiers: KeyModifiers) -> bool {
        modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && key.eq_ignore_ascii_case("o")
    }

    /// Clears any armed first-tap timestamp (e.g. when focus shifts to a modal overlay).
    pub fn reset(&mut self) {
        self.pending_tap_ms = None;
    }

    /// Returns `true` when a first `Cmd+O` tap is armed and still within [`CMD_O_DOUBLE_TAP_WINDOW_MS`] of `now_ms`.
    pub fn is_armed_at(&self, now_ms: u64) -> bool {
        self.pending_tap_ms
            .is_some_and(|prev_ms| now_ms.saturating_sub(prev_ms) <= CMD_O_DOUBLE_TAP_WINDOW_MS)
    }

    /// Feeds one keydown event into the `Cmd+O` double-tap detector using monotonic `now_ms`.
    ///
    /// Ignores OS key-repeat events (`is_repeat == true`), cancels any pending first tap on any
    /// non-`Cmd+O` keystroke, and triggers only when two distinct plain `Cmd+O` presses arrive
    /// within [`CMD_O_DOUBLE_TAP_WINDOW_MS`].
    pub fn record_key_down(
        &mut self,
        key: &str,
        modifiers: KeyModifiers,
        is_repeat: bool,
        now_ms: u64,
    ) -> CmdODoubleTapOutcome {
        if !Self::is_plain_cmd_o(key, modifiers) {
            self.pending_tap_ms = None;
            return CmdODoubleTapOutcome::Ignored;
        }
        if is_repeat {
            return CmdODoubleTapOutcome::Ignored;
        }
        if let Some(prev_ms) = self.pending_tap_ms
            && now_ms.saturating_sub(prev_ms) <= CMD_O_DOUBLE_TAP_WINDOW_MS
        {
            self.pending_tap_ms = None;
            return CmdODoubleTapOutcome::Triggered;
        }
        self.pending_tap_ms = Some(now_ms);
        CmdODoubleTapOutcome::FirstTapArmed
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CMD_O_DOUBLE_TAP_WINDOW_MS, CmdODoubleTapDetector, CmdODoubleTapOutcome, KeyModifiers,
    };

    fn cmd_only() -> KeyModifiers {
        KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        }
    }

    #[test]
    fn cmd_o_double_tap_triggers_within_window_and_resets() {
        let mut detector = CmdODoubleTapDetector::default();
        assert_eq!(
            detector.record_key_down("o", cmd_only(), false, 1_000),
            CmdODoubleTapOutcome::FirstTapArmed
        );
        assert!(detector.is_armed_at(1_200));
        assert_eq!(
            detector.record_key_down("O", cmd_only(), false, 1_000 + CMD_O_DOUBLE_TAP_WINDOW_MS),
            CmdODoubleTapOutcome::Triggered
        );
        assert!(!detector.is_armed_at(1_000 + CMD_O_DOUBLE_TAP_WINDOW_MS));
        assert_eq!(
            detector.record_key_down("o", cmd_only(), false, 1_500),
            CmdODoubleTapOutcome::FirstTapArmed
        );
    }

    #[test]
    fn cmd_o_single_tap_timeout_and_repeats_never_misfire() {
        let mut detector = CmdODoubleTapDetector::default();
        assert_eq!(
            detector.record_key_down("o", cmd_only(), false, 1_000),
            CmdODoubleTapOutcome::FirstTapArmed
        );
        assert_eq!(
            detector.record_key_down("o", cmd_only(), true, 1_050),
            CmdODoubleTapOutcome::Ignored
        );
        assert_eq!(
            detector.record_key_down(
                "o",
                cmd_only(),
                false,
                1_000 + CMD_O_DOUBLE_TAP_WINDOW_MS + 1,
            ),
            CmdODoubleTapOutcome::FirstTapArmed
        );
    }

    #[test]
    fn cmd_o_intervening_key_or_extra_modifiers_cancel_pending_tap() {
        let mut detector = CmdODoubleTapDetector::default();
        assert_eq!(
            detector.record_key_down("o", cmd_only(), false, 1_000),
            CmdODoubleTapOutcome::FirstTapArmed
        );
        assert_eq!(
            detector.record_key_down("k", cmd_only(), false, 1_100),
            CmdODoubleTapOutcome::Ignored
        );
        assert_eq!(
            detector.record_key_down("o", cmd_only(), false, 1_200),
            CmdODoubleTapOutcome::FirstTapArmed
        );
        let cmd_shift = KeyModifiers {
            platform: true,
            shift: true,
            ..KeyModifiers::default()
        };
        assert_eq!(
            detector.record_key_down("o", cmd_shift, false, 1_250),
            CmdODoubleTapOutcome::Ignored
        );
        assert!(!detector.is_armed_at(1_260));
    }
}
