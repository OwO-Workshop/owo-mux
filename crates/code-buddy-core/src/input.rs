use std::fmt;
use std::path::PathBuf;

use crate::selection::{
    TerminalCellPoint, is_blank_cell, logical_line_row_bounds, snap_logical_line_point,
};
use crate::terminal::{CellSemanticContent, TerminalSnapshot};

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
    /// Uniform inner canvas padding in logical pixels.
    pub padding_px: u32,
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
    /// Plain unmodified zero-drag single click (subject to OSC 133 prompt gating when shell integration is active).
    PlainClick,
    /// Explicit `Option+Click` override anywhere on the cursor's active logical line.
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

/// Flattened non-spacer grapheme cell along the cursor's soft-wrapped logical line.
pub(crate) struct LogicalLineCell {
    pub(crate) point: TerminalCellPoint,
    pub(crate) is_blank: bool,
    pub(crate) semantic: CellSemanticContent,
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
    if context.mouse_tracking_enabled
        || context.active_screen_is_alternate
        || !context.viewport_is_active
        || !snapshot.cursor.visible
    {
        return None;
    }

    let cursor_row = usize::from(snapshot.cursor.row);
    let target_row = usize::from(target.row);
    let cursor_row_cells = snapshot.row_cells(cursor_row)?;
    let target_row_cells = snapshot.row_cells(target_row)?;
    if usize::from(snapshot.cursor.col) >= cursor_row_cells.len()
        || usize::from(target.col) >= target_row_cells.len()
    {
        return None;
    }

    let (top_row, bottom_row) = logical_line_row_bounds(snapshot, cursor_row);
    if target_row < top_row || target_row > bottom_row {
        return None;
    }

    let cursor_point = snap_logical_line_point(
        snapshot,
        TerminalCellPoint {
            col: snapshot.cursor.col,
            row: snapshot.cursor.row,
        },
        bottom_row,
    )?;
    let target_point = snap_logical_line_point(snapshot, target, bottom_row)?;

    let mut flat_cells: Vec<LogicalLineCell> = Vec::new();
    let mut exact_cursor_index: Option<usize> = None;
    let mut exact_target_index: Option<usize> = None;

    for row_idx in top_row..=bottom_row {
        let Some(row_cells) = snapshot.row_cells(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        for (col_idx, cell) in row_cells.iter().enumerate() {
            if cell.display_width == 0 {
                continue;
            }
            let Ok(col_u16) = u16::try_from(col_idx) else {
                continue;
            };
            let cell_point = TerminalCellPoint {
                col: col_u16,
                row: row_u16,
            };
            let current_index = flat_cells.len();
            flat_cells.push(LogicalLineCell {
                point: cell_point,
                is_blank: is_blank_cell(snapshot, cell),
                semantic: cell.semantic_content,
            });
            if cell_point == cursor_point {
                exact_cursor_index = Some(current_index);
            }
            if cell_point == target_point {
                exact_target_index = Some(current_index);
            }
        }
    }

    let last_flat_idx = flat_cells.len().checked_sub(1)?;
    let cursor_cell_index =
        resolve_flat_index(&flat_cells, cursor_point, exact_cursor_index, last_flat_idx);
    let target_index =
        resolve_flat_index(&flat_cells, target_point, exact_target_index, last_flat_idx);
    let cursor_pos = if context.cursor_pending_wrap && cursor_cell_index == last_flat_idx {
        cursor_cell_index.checked_add(1)?
    } else {
        cursor_cell_index
    };

    let (min_index, max_index) =
        compute_editable_logical_bounds(&flat_cells, cursor_cell_index, cursor_pos, last_flat_idx);
    let clamped_target = target_index.clamp(min_index, max_index);
    if clamped_target == cursor_pos {
        return None;
    }

    let (steps, direction_code) = if clamped_target < cursor_pos {
        (cursor_pos - clamped_target, b'D')
    } else {
        (clamped_target - cursor_pos, b'C')
    };

    let capped_steps = steps.min(MAX_CLICK_CURSOR_ARROW_STEPS);
    Some(repeat_arrow_sequence(
        direction_code,
        capped_steps,
        context.application_cursor_keys,
    ))
}

/// Resolves a snapped cell point into its flattened non-spacer index, falling back to nearest in reading order.
pub(crate) fn resolve_flat_index(
    flat_cells: &[LogicalLineCell],
    point: TerminalCellPoint,
    exact: Option<usize>,
    last_flat_idx: usize,
) -> usize {
    if let Some(index) = exact {
        return index;
    }
    match flat_cells.binary_search_by_key(&point, |cell| cell.point) {
        Ok(index) => index,
        Err(insert_pos) => insert_pos.min(last_flat_idx),
    }
}

/// Computes the inclusive upper editable index from `last_non_blank`, clamped at `last_flat_idx` yet never below `cursor_pos`.
pub(crate) fn max_editable_index(
    last_non_blank: Option<usize>,
    cursor_pos: usize,
    last_flat_idx: usize,
) -> usize {
    last_non_blank.map_or(cursor_pos, |idx| {
        idx.saturating_add(1).min(last_flat_idx).max(cursor_pos)
    })
}

/// Computes inclusive `[min_index, max_index]` editable cursor bounds honoring OSC 133 `Input`/`Prompt` and trailing blanks.
pub(crate) fn compute_editable_logical_bounds(
    flat_cells: &[LogicalLineCell],
    cursor_cell_index: usize,
    cursor_pos: usize,
    last_flat_idx: usize,
) -> (usize, usize) {
    if let Some(first_input) = flat_cells
        .iter()
        .position(|cell| cell.semantic == CellSemanticContent::Input)
    {
        let min_index = first_input.min(cursor_pos);
        let last_non_blank_input = flat_cells
            .iter()
            .rposition(|cell| cell.semantic == CellSemanticContent::Input && !cell.is_blank);
        let max_index = max_editable_index(last_non_blank_input, cursor_pos, last_flat_idx);
        return (min_index, max_index);
    }

    if flat_cells
        .iter()
        .any(|cell| cell.semantic == CellSemanticContent::Prompt)
    {
        let last_prompt_before_cursor = flat_cells.get(..=cursor_cell_index).and_then(|prefix| {
            prefix
                .iter()
                .rposition(|cell| cell.semantic == CellSemanticContent::Prompt)
        });
        let min_index = last_prompt_before_cursor
            .map_or(0, |idx| idx.saturating_add(1).min(last_flat_idx))
            .min(cursor_pos);
        let first_prompt_after_cursor = flat_cells
            .get(cursor_cell_index.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic == CellSemanticContent::Prompt)
            })
            .map(|offset| cursor_cell_index.saturating_add(1).saturating_add(offset));
        let search_end = first_prompt_after_cursor.unwrap_or(flat_cells.len());
        let last_non_blank = flat_cells
            .get(min_index..search_end)
            .and_then(|slice| slice.iter().rposition(|cell| !cell.is_blank))
            .map(|offset| min_index.saturating_add(offset));
        let max_index = max_editable_index(last_non_blank, cursor_pos, last_flat_idx);
        return (min_index, max_index);
    }

    let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
    let max_index = max_editable_index(last_non_blank, cursor_pos, last_flat_idx);
    (0, max_index)
}
