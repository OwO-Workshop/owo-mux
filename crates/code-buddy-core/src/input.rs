use std::fmt;
use std::path::PathBuf;

use crate::selection::{TerminalCellPoint, logical_line_row_bounds, snap_spacer_to_lead_col};
use crate::terminal::{CellSemanticContent, TerminalCell, TerminalSnapshot};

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
/// Maximum 1-based cell coordinate representable in legacy 6-byte X10 mouse reports (`223 + 32 = 255`).
const MAX_X10_MOUSE_COORDINATE: u32 = 223;
/// Maximum Up/Down arrow steps emitted per scroll wheel event under `DECSET 1007` (`ALT_SCROLL`).
pub const MAX_ALT_SCROLL_STEPS: usize = 64;
/// Maximum Left/Right arrow steps synthesized for a single click-to-position cursor gesture.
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
    Press,
    Release,
    Motion,
}

/// Platform-neutral mouse button or scroll-wheel identity for terminal mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMouseButton {
    Left,
    Middle,
    Right,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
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
    pub action: TerminalMouseAction,
    pub button: Option<TerminalMouseButton>,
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
    pub width_px: u32,
    pub height_px: u32,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    pub padding_px: u32,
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
    if tracking_mode == TerminalMouseTrackingMode::None {
        return Vec::new();
    }

    let is_wheel = matches!(
        event.button,
        Some(
            TerminalMouseButton::ScrollUp
                | TerminalMouseButton::ScrollDown
                | TerminalMouseButton::ScrollLeft
                | TerminalMouseButton::ScrollRight
        )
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
            Some(TerminalMouseButton::Left) => 0,
            Some(TerminalMouseButton::Middle) => 1,
            Some(TerminalMouseButton::Right) => 2,
            Some(TerminalMouseButton::ScrollUp) => 64,
            Some(TerminalMouseButton::ScrollDown) => 65,
            Some(TerminalMouseButton::ScrollLeft) => 66,
            Some(TerminalMouseButton::ScrollRight) => 67,
            None => return Vec::new(),
        },
        TerminalMouseAction::Release => {
            if is_wheel {
                return Vec::new();
            }
            match format {
                TerminalMouseFormat::Sgr => match event.button {
                    Some(TerminalMouseButton::Left) => 0,
                    Some(TerminalMouseButton::Middle) => 1,
                    Some(TerminalMouseButton::Right) => 2,
                    _ => 3,
                },
                TerminalMouseFormat::X10 => 3,
            }
        }
        TerminalMouseAction::Motion => {
            if is_wheel {
                return Vec::new();
            }
            let button_bits = match event.button {
                Some(TerminalMouseButton::Left) => 0,
                Some(TerminalMouseButton::Middle) => 1,
                Some(TerminalMouseButton::Right) => 2,
                _ => 3,
            };
            32 | button_bits
        }
    };

    if tracking_mode != TerminalMouseTrackingMode::X10 {
        if event.modifiers.shift {
            cb |= 4;
        }
        if event.modifiers.alt {
            cb |= 8;
        }
        if event.modifiers.control {
            cb |= 16;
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
            let Some(cb_byte) = cb.checked_add(32) else {
                return Vec::new();
            };
            let Ok(cx_byte) = u8::try_from(cx + 32) else {
                return Vec::new();
            };
            let Ok(cy_byte) = u8::try_from(cy + 32) else {
                return Vec::new();
            };
            vec![ASCII_ESC, b'[', b'M', cb_byte, cx_byte, cy_byte]
        }
    }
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
    let prefix = if application_cursor_keys { b'O' } else { b'[' };
    let code = if delta_lines > 0 { b'A' } else { b'B' };
    let sequence = [ASCII_ESC, prefix, code];
    let mut output = Vec::with_capacity(steps.saturating_mul(sequence.len()));
    for _ in 0..steps {
        output.extend_from_slice(&sequence);
    }
    output
}

/// Terminal state gates verified before synthesizing click-to-position cursor arrow sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClickCursorContext {
    pub mouse_tracking_enabled: bool,
    pub active_screen_is_alternate: bool,
    pub viewport_is_active: bool,
    pub application_cursor_keys: bool,
}

/// Flattened non-spacer grapheme cell along the cursor's soft-wrapped logical line.
struct LogicalLineCell {
    point: TerminalCellPoint,
    is_blank: bool,
    semantic: CellSemanticContent,
}

/// Computes safe Left/Right arrow escape bytes to move the terminal cursor to `target` on the same logical line.
///
/// Enforces every hard safety gate (`mouse_tracking == false`, primary screen, active live viewport,
/// visible cursor, and same soft-wrapped logical line), counts wide glyphs as 1 grapheme step,
/// clamps to non-blank content and OSC 133 `Input` prompt bounds when present, caps at
/// `MAX_CLICK_CURSOR_ARROW_STEPS`, respects `DECCKM`, and never emits Up/Down arrows.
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
    let cursor_row_data = snapshot.rows_data.get(cursor_row)?;
    let target_row_data = snapshot.rows_data.get(target_row)?;
    if usize::from(snapshot.cursor.col) >= cursor_row_data.cells.len()
        || usize::from(target.col) >= target_row_data.cells.len()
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
        let Some(row) = snapshot.rows_data.get(row_idx) else {
            continue;
        };
        let Ok(row_u16) = u16::try_from(row_idx) else {
            continue;
        };
        for (col_idx, cell) in row.cells.iter().enumerate() {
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
                is_blank: is_blank_cell(cell),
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
    let cursor_index =
        resolve_flat_index(&flat_cells, cursor_point, exact_cursor_index, last_flat_idx);
    let target_index =
        resolve_flat_index(&flat_cells, target_point, exact_target_index, last_flat_idx);

    let (min_index, max_index) =
        compute_editable_logical_bounds(&flat_cells, cursor_index, last_flat_idx);
    let clamped_target = target_index.clamp(min_index, max_index);
    if clamped_target == cursor_index {
        return None;
    }

    let prefix = if context.application_cursor_keys {
        b'O'
    } else {
        b'['
    };
    let (steps, direction_code) = if clamped_target < cursor_index {
        (cursor_index - clamped_target, b'D')
    } else {
        (clamped_target - cursor_index, b'C')
    };

    let capped_steps = steps.min(MAX_CLICK_CURSOR_ARROW_STEPS);
    let sequence = [ASCII_ESC, prefix, direction_code];
    let mut output = Vec::with_capacity(capped_steps.saturating_mul(sequence.len()));
    for _ in 0..capped_steps {
        output.extend_from_slice(&sequence);
    }
    Some(output)
}

/// Snaps spacer tail cells left to their wide lead cell and wrapped margin spacer heads to the next row.
fn snap_logical_line_point(
    snapshot: &TerminalSnapshot,
    point: TerminalCellPoint,
    bottom_row: usize,
) -> Option<TerminalCellPoint> {
    let mut row_idx = usize::from(point.row);
    let mut col_idx = usize::from(point.col);
    let row = snapshot.rows_data.get(row_idx)?;
    if col_idx >= row.cells.len() {
        return None;
    }
    let snapped_col = snap_spacer_to_lead_col(&row.cells, col_idx);
    if snapped_col != col_idx {
        col_idx = snapped_col;
    } else if row
        .cells
        .get(col_idx)
        .is_some_and(|cell| cell.display_width == 0)
        && row.wrapped
        && row_idx < bottom_row
    {
        row_idx += 1;
        col_idx = 0;
    }
    Some(TerminalCellPoint {
        col: u16::try_from(col_idx).ok()?,
        row: u16::try_from(row_idx).ok()?,
    })
}

/// Resolves a snapped cell point into its flattened non-spacer index, falling back to nearest in reading order.
fn resolve_flat_index(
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

/// Computes inclusive `[min_index, max_index]` editable cursor bounds honoring OSC 133 `Input`/`Prompt` and trailing blanks.
fn compute_editable_logical_bounds(
    flat_cells: &[LogicalLineCell],
    cursor_index: usize,
    last_flat_idx: usize,
) -> (usize, usize) {
    if let Some(first_input) = flat_cells
        .iter()
        .position(|cell| cell.semantic == CellSemanticContent::Input)
    {
        let min_index = first_input.min(cursor_index);
        let last_non_blank_input = flat_cells
            .iter()
            .rposition(|cell| cell.semantic == CellSemanticContent::Input && !cell.is_blank);
        let max_index = last_non_blank_input.map_or(cursor_index, |idx| {
            idx.saturating_add(1).min(last_flat_idx).max(cursor_index)
        });
        return (min_index, max_index);
    }

    if flat_cells
        .iter()
        .any(|cell| cell.semantic == CellSemanticContent::Prompt)
    {
        let last_prompt_before_cursor = flat_cells.get(..=cursor_index).and_then(|prefix| {
            prefix
                .iter()
                .rposition(|cell| cell.semantic == CellSemanticContent::Prompt)
        });
        let min_index = last_prompt_before_cursor
            .map_or(0, |idx| idx.saturating_add(1).min(last_flat_idx))
            .min(cursor_index);
        let first_prompt_after_cursor = flat_cells
            .get(cursor_index.saturating_add(1)..)
            .and_then(|tail| {
                tail.iter()
                    .position(|cell| cell.semantic == CellSemanticContent::Prompt)
            })
            .map(|offset| cursor_index.saturating_add(1).saturating_add(offset));
        let search_end = first_prompt_after_cursor.unwrap_or(flat_cells.len());
        let last_non_blank = flat_cells
            .get(min_index..search_end)
            .and_then(|slice| slice.iter().rposition(|cell| !cell.is_blank))
            .map(|offset| min_index.saturating_add(offset));
        let max_index = last_non_blank.map_or(cursor_index, |idx| {
            idx.saturating_add(1).min(last_flat_idx).max(cursor_index)
        });
        return (min_index, max_index);
    }

    let last_non_blank = flat_cells.iter().rposition(|cell| !cell.is_blank);
    let max_index = last_non_blank.map_or(cursor_index, |idx| {
        idx.saturating_add(1).min(last_flat_idx).max(cursor_index)
    });
    (0, max_index)
}

/// Returns `true` when a terminal cell holds empty, invisible, or whitespace-only text.
fn is_blank_cell(cell: &TerminalCell) -> bool {
    cell.text.is_empty() || cell.style.invisible || cell.text.chars().all(char::is_whitespace)
}
