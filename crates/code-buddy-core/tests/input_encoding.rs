use code_buddy_core::{KeyModifiers, TerminalKeyInput, encode_key_input, encode_paste_bytes};

#[test]
fn printable_control_and_macos_option_keys_encode_to_expected_vt_bytes() {
    let plain_a = TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    };
    assert_eq!(encode_key_input(&plain_a, false), Some(b"a".to_vec()));

    let ctrl_c = TerminalKeyInput {
        key: "c".into(),
        key_char: None,
        modifiers: KeyModifiers {
            control: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input(&ctrl_c, false), Some(vec![0x03]));

    let ctrl_slash = TerminalKeyInput {
        key: "/".into(),
        key_char: Some("/".into()),
        modifiers: KeyModifiers {
            control: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input(&ctrl_slash, false), Some(vec![0x1F]));

    // Unrecognized Ctrl+<key> must not drop Ctrl and emit raw text.
    let ctrl_one = TerminalKeyInput {
        key: "1".into(),
        key_char: Some("1".into()),
        modifiers: KeyModifiers {
            control: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input(&ctrl_one, false), None);

    let cmd_c = TerminalKeyInput {
        key: "c".into(),
        key_char: Some("c".into()),
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input(&cmd_c, false), None);

    // Regression: macOS Option+b sets key_char to composed `∫`; encoder must send ESC + 'b'.
    let macos_option_b = TerminalKeyInput {
        key: "b".into(),
        key_char: Some("∫".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input(&macos_option_b, false),
        Some(b"\x1bb".to_vec())
    );
}

#[test]
fn special_and_cursor_keys_respect_application_mode_and_modifiers() {
    let up = TerminalKeyInput {
        key: "up".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    };
    assert_eq!(encode_key_input(&up, false), Some(b"\x1b[A".to_vec()));
    assert_eq!(encode_key_input(&up, true), Some(b"\x1bOA".to_vec()));

    let shift_tab = TerminalKeyInput {
        key: "tab".into(),
        key_char: None,
        modifiers: KeyModifiers {
            shift: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input(&shift_tab, false),
        Some(b"\x1b[Z".to_vec())
    );

    let enter = TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    };
    assert_eq!(encode_key_input(&enter, false), Some(b"\r".to_vec()));

    let backspace = TerminalKeyInput {
        key: "backspace".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    };
    assert_eq!(encode_key_input(&backspace, false), Some(vec![0x7F]));
}

#[test]
fn paste_encoding_normalizes_newlines_and_prevents_nested_bracketed_paste_escape() {
    assert_eq!(encode_paste_bytes("ls\r\npwd\n", false), b"ls\rpwd\r");
    assert_eq!(
        encode_paste_bytes("hello\nworld", true),
        b"\x1b[200~hello\rworld\x1b[201~"
    );
    // Regression: nested `\x1b[20\x1b[201~1~` must not reassemble into an active `\x1b[201~`.
    assert_eq!(
        encode_paste_bytes("safe\x1b[20\x1b[201~1~injected\u{9b}201~end", true),
        b"\x1b[200~safeinjectedend\x1b[201~"
    );
}
