/// Start marker for DECSET 2004 bracketed paste payloads.
const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
/// End marker for DECSET 2004 bracketed paste payloads.
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";
/// End marker as UTF-8 str stripped from untrusted clipboard text to prevent escape injection.
const BRACKETED_PASTE_END_STR: &str = "\x1b[201~";

/// Modifier flags held during a keyboard event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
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
    pub key: String,
    pub key_char: Option<String>,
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
            let mut prefixed = vec![0x1B];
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
            vec![0x1B, 0x7F]
        } else {
            vec![0x7F]
        }),
        "tab" => Some(if input.modifiers.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        "escape" => Some(vec![0x1B]),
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
        "f1" => Some(encode_ss3_or_csi_f_key(b'P', input.modifiers)),
        "f2" => Some(encode_ss3_or_csi_f_key(b'Q', input.modifiers)),
        "f3" => Some(encode_ss3_or_csi_f_key(b'R', input.modifiers)),
        "f4" => Some(encode_ss3_or_csi_f_key(b'S', input.modifiers)),
        "f5" => Some(encode_tilde_key(15, input.modifiers)),
        "f6" => Some(encode_tilde_key(17, input.modifiers)),
        "f7" => Some(encode_tilde_key(18, input.modifiers)),
        "f8" => Some(encode_tilde_key(19, input.modifiers)),
        "f9" => Some(encode_tilde_key(20, input.modifiers)),
        "f10" => Some(encode_tilde_key(21, input.modifiers)),
        "f11" => Some(encode_tilde_key(23, input.modifiers)),
        "f12" => Some(encode_tilde_key(24, input.modifiers)),
        _ => {
            let text = input
                .key_char
                .as_deref()
                .filter(|value| !value.is_empty())
                .or_else(|| (key.chars().count() == 1).then_some(key))?;
            if input.modifiers.alt {
                let mut bytes = Vec::with_capacity(1 + text.len());
                bytes.push(0x1B);
                bytes.extend_from_slice(text.as_bytes());
                Some(bytes)
            } else {
                Some(text.as_bytes().to_vec())
            }
        }
    }
}

/// Encodes clipboard text for terminal pasting, normalizing line endings and wrapping in bracketed paste when active.
pub fn encode_paste_bytes(text: &str, bracketed_paste: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed_paste {
        return normalized.into_bytes();
    }

    let sanitized = normalized.replace(BRACKETED_PASTE_END_STR, "");
    let mut output = Vec::with_capacity(
        BRACKETED_PASTE_START.len() + sanitized.len() + BRACKETED_PASTE_END.len(),
    );
    output.extend_from_slice(BRACKETED_PASTE_START);
    output.extend_from_slice(sanitized.as_bytes());
    output.extend_from_slice(BRACKETED_PASTE_END);
    output
}

fn encode_control_key(key: &str) -> Option<Vec<u8>> {
    match key {
        "space" | "@" | "2" => Some(vec![0x00]),
        "[" | "3" => Some(vec![0x1B]),
        "\\" | "4" => Some(vec![0x1C]),
        "]" | "5" => Some(vec![0x1D]),
        "^" | "6" => Some(vec![0x1E]),
        "_" | "7" | "-" => Some(vec![0x1F]),
        "?" | "8" => Some(vec![0x7F]),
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

fn encode_cursor_key(code: u8, modifiers: KeyModifiers, application_cursor_keys: bool) -> Vec<u8> {
    if let Some(mod_param) = modifiers.xterm_parameter() {
        return format!("\x1b[1;{mod_param}{}", char::from(code)).into_bytes();
    }
    let prefix = if application_cursor_keys { b'O' } else { b'[' };
    vec![0x1B, prefix, code]
}

fn encode_ss3_or_csi_f_key(code: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if let Some(mod_param) = modifiers.xterm_parameter() {
        return format!("\x1b[1;{mod_param}{}", char::from(code)).into_bytes();
    }
    vec![0x1B, b'O', code]
}

fn encode_tilde_key(code: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if let Some(mod_param) = modifiers.xterm_parameter() {
        return format!("\x1b[{code};{mod_param}~").into_bytes();
    }
    format!("\x1b[{code}~").into_bytes()
}
