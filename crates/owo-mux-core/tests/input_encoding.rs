use std::path::PathBuf;

use owo_mux_core::{
    DropPathError, KITTY_FLAG_DISAMBIGUATE, KITTY_FLAG_REPORT_ALL_KEYS, KITTY_FLAG_REPORT_EVENTS,
    KeyModifiers, TerminalKeyAction, TerminalKeyEvent, TerminalKeyInput,
    encode_key_event_with_options, encode_key_input, encode_paste_bytes, format_dropped_paths,
    format_shell_path, is_unsafe_paste, shell_single_quote,
};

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

/// Mirrors Ghostty `clipboard-paste-protection`: unbracketed newlines would run line by line.
#[test]
fn multi_line_paste_is_unsafe_only_without_bracketed_paste() {
    assert!(is_unsafe_paste("rm -rf build\nls", false));
    assert!(is_unsafe_paste("echo hi\r", false));
    assert!(is_unsafe_paste("ls\n", false));
    assert!(!is_unsafe_paste("ls -la", false));
    assert!(!is_unsafe_paste("", false));
    assert!(!is_unsafe_paste("line one\nline two", true));
}

#[test]
fn format_dropped_paths_quotes_metacharacters_preserves_safe_paths_and_rejects_nul_bytes()
-> Result<(), DropPathError> {
    assert_eq!(shell_single_quote("it's safe"), "'it'\\''s safe'");
    assert_eq!(format_dropped_paths(&[])?, "");

    let safe = PathBuf::from("/workspace/owo-mux/src/main.rs");
    assert_eq!(
        format_dropped_paths(&[safe])?,
        "/workspace/owo-mux/src/main.rs"
    );

    let all_safe_chars = PathBuf::from("/a_Z0-9.:@%+=,-/file");
    assert_eq!(
        format_dropped_paths(&[all_safe_chars])?,
        "/a_Z0-9.:@%+=,-/file"
    );

    let spaced = PathBuf::from("/home/user/My Documents/Bob's $(rm -rf) & file.txt");
    let plain = PathBuf::from("/tmp/ok-file.log");
    assert_eq!(
        format_dropped_paths(&[spaced, plain])?,
        "'/home/user/My Documents/Bob'\\''s $(rm -rf) & file.txt' /tmp/ok-file.log"
    );

    assert_eq!(format_shell_path("file*glob?.txt")?, "'file*glob?.txt'");
    assert_eq!(format_shell_path(""), Err(DropPathError::EmptyPath));

    let nul_path = PathBuf::from("/tmp/bad\0name");
    assert_eq!(
        format_dropped_paths(&[nul_path]),
        Err(DropPathError::ContainsNulByte)
    );
    for bad_ctrl in [
        "/tmp/bad\nname",
        "/tmp/Icon\r",
        "/tmp/ctrl\x03c",
        "/tmp/esc\x1b[201~",
        "/tmp/del\x7f",
        "/tmp/c1-csi-\u{009b}31m",
        "/tmp/c1-nel-\u{0085}next",
        "/tmp/c1-osc-\u{009d}0;title",
    ] {
        assert_eq!(
            format_shell_path(bad_ctrl),
            Err(DropPathError::ContainsControlChar)
        );
    }
    let macos_screenshot = "/Users/me/Desktop/Screenshot 2026-04-12 at 1.23.45\u{202f}PM.png";
    assert_eq!(
        format_shell_path(macos_screenshot)?,
        "'/Users/me/Desktop/Screenshot 2026-04-12 at 1.23.45\u{202f}PM.png'"
    );
    assert_eq!(
        format_dropped_paths(&[PathBuf::from("")]),
        Err(DropPathError::EmptyPath)
    );
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let non_utf8 = PathBuf::from(OsStr::from_bytes(b"/tmp/invalid-\xff-name"));
        assert_eq!(
            format_dropped_paths(&[non_utf8]),
            Err(DropPathError::NonUtf8Path)
        );
    }
    Ok(())
}

#[test]
fn fallback_encoder_preserves_ctrl_on_enter_tab_backspace_and_escape() {
    let ctrl = KeyModifiers {
        control: true,
        ..KeyModifiers::default()
    };
    for (key, expected) in [
        ("enter", &b"\x1b[13;5u"[..]),
        ("tab", &b"\x1b[9;5u"[..]),
        ("backspace", &b"\x1b[127;5u"[..]),
        ("escape", &b"\x1b[27;5u"[..]),
    ] {
        let input = TerminalKeyInput {
            key: key.into(),
            key_char: None,
            modifiers: ctrl,
        };
        assert_eq!(
            encode_key_input(&input, false),
            Some(expected.to_vec()),
            "Ctrl+{key} must not silently drop Ctrl"
        );
    }

    let ctrl_shift_enter = TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers {
            control: true,
            shift: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input(&ctrl_shift_enter, false),
        Some(b"\x1b[13;6u".to_vec())
    );
}

#[test]
fn kitty_keyboard_protocol_disambiguates_modifiers_events_and_composition() {
    let shift_enter = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers {
            shift: true,
            ..KeyModifiers::default()
        },
    });
    assert_eq!(shift_enter.action, TerminalKeyAction::Press);
    assert_eq!(
        encode_key_event_with_options(&shift_enter, false, true, 0),
        Some(b"\n".to_vec())
    );
    assert_eq!(
        encode_key_event_with_options(&shift_enter, false, true, KITTY_FLAG_DISAMBIGUATE),
        Some(b"\x1b[13;2u".to_vec())
    );

    let shift_enter_repeat = shift_enter.clone().with_action(TerminalKeyAction::Repeat);
    let shift_enter_release = shift_enter.clone().with_action(TerminalKeyAction::Release);
    assert_eq!(
        encode_key_event_with_options(&shift_enter_release, false, true, KITTY_FLAG_DISAMBIGUATE),
        None
    );
    let flags = KITTY_FLAG_DISAMBIGUATE | KITTY_FLAG_REPORT_EVENTS;
    assert_eq!(
        encode_key_event_with_options(&shift_enter_repeat, false, true, flags),
        Some(b"\x1b[13;2:2u".to_vec())
    );
    assert_eq!(
        encode_key_event_with_options(&shift_enter_release, false, true, flags),
        Some(b"\x1b[13;2:3u".to_vec())
    );

    let ctrl_enter = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers {
            control: true,
            ..KeyModifiers::default()
        },
    });
    assert_eq!(
        encode_key_event_with_options(&ctrl_enter, false, true, KITTY_FLAG_DISAMBIGUATE),
        Some(b"\x1b[13;5u".to_vec())
    );

    let esc = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "escape".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    });
    assert_eq!(
        encode_key_event_with_options(&esc, false, true, KITTY_FLAG_DISAMBIGUATE),
        Some(b"\x1b[27u".to_vec())
    );

    let composing_a = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    })
    .with_composing(true);
    assert_eq!(
        encode_key_event_with_options(&composing_a, false, true, KITTY_FLAG_REPORT_ALL_KEYS),
        None
    );

    let shifted_ctrl = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "!".into(),
        key_char: Some("!".into()),
        modifiers: KeyModifiers {
            control: true,
            shift: true,
            ..KeyModifiers::default()
        },
    })
    .with_unshifted_codepoint(Some('1'));
    assert_eq!(
        encode_key_event_with_options(&shifted_ctrl, false, true, KITTY_FLAG_DISAMBIGUATE),
        Some(b"\x1b[49;6u".to_vec())
    );

    let up_release = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "up".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    })
    .with_action(TerminalKeyAction::Release);
    assert_eq!(
        encode_key_event_with_options(&up_release, false, true, KITTY_FLAG_REPORT_EVENTS),
        Some(b"\x1b[1;1:3A".to_vec())
    );

    let plain_a = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    });
    assert_eq!(
        encode_key_event_with_options(
            &plain_a.clone().with_action(TerminalKeyAction::Repeat),
            false,
            true,
            flags
        ),
        Some(b"a".to_vec())
    );
    assert_eq!(
        encode_key_event_with_options(
            &plain_a.with_action(TerminalKeyAction::Release),
            false,
            true,
            flags
        ),
        None
    );

    let opt_b = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "b".into(),
        key_char: Some("∫".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    });
    assert_eq!(
        encode_key_event_with_options(&opt_b, false, false, KITTY_FLAG_REPORT_ALL_KEYS),
        Some("∫".as_bytes().to_vec())
    );
    assert_eq!(
        encode_key_event_with_options(
            &opt_b.with_action(TerminalKeyAction::Release),
            false,
            false,
            KITTY_FLAG_REPORT_ALL_KEYS | KITTY_FLAG_REPORT_EVENTS
        ),
        None
    );

    for (key, expected) in [
        ("tab", &b"\x1b[9;5u"[..]),
        ("backspace", &b"\x1b[127;5u"[..]),
        ("escape", &b"\x1b[27;5u"[..]),
    ] {
        let ctrl_key = TerminalKeyEvent::from_input(TerminalKeyInput {
            key: key.into(),
            key_char: None,
            modifiers: KeyModifiers {
                control: true,
                ..KeyModifiers::default()
            },
        });
        assert_eq!(
            encode_key_event_with_options(&ctrl_key, false, true, KITTY_FLAG_DISAMBIGUATE),
            Some(expected.to_vec())
        );
    }
}
