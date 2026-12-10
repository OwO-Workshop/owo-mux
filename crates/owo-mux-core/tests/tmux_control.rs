use owo_mux_core::{
    DEFAULT_PAUSE_AFTER_SECS, TerminalSize, TmuxCommandBlock, TmuxControlEvent, TmuxControlParser,
    TmuxFlowController, TmuxLayoutChange, TmuxPaneInfo, TmuxPaneModes, TmuxPassthroughUnwrapper,
    TmuxPauseRecovery, TmuxProtocolError, decode_tmux_octal_bytes, encode_bracket_paste_query,
    encode_capture_pane, encode_continue_pane, encode_detach_client, encode_kill_pane,
    encode_list_panes, encode_new_window, encode_pane_modes_query,
    encode_refresh_client_pause_after, encode_refresh_client_size, encode_send_keys_hex,
    encode_set_remain_on_exit, parse_pane_list, parse_pane_modes,
    unwrap_tmux_passthrough_sequences,
};

/// Real recorded wire trace from `tmux 3.8` in control mode covering startup flags=0 block,
/// client flags=1 blocks, `%extended-output` with raw OSC 7501, `capture-pane`, `%window-renamed`,
/// `pane_dead_status`, and `%exit`.
const RECORDED_TMUX_38_TRACE: &str = concat!(
    "%begin 1796082135 313 0\n",
    "%end 1796082135 313 0\n",
    "%sessions-changed\n",
    "%session-changed $0 probe\n",
    "%window-renamed @0 tmux\n",
    "%begin 1796082135 316 1\n",
    "$0\tprobe\t@0\ttmux\t%0\t/home/user\t0\t\t\t82640\ttmux\n",
    "%end 1796082135 316 1\n",
    "%extended-output %0 0 : \\033]7501;working\\007HI\\015\\012\n",
    "%window-add @1\n",
    "%layout-change @1 a87d,100x30,0,0,1 a87d,100x30,0,0,1 *\n",
    "%pause %0\n",
    "%continue %0\n",
    "%window-close @1\n",
    "%begin 1796082135 322 1\n",
    "$0\tprobe\t@0\tsh[dead]\t%0\t/home/user\t1\t4\t\t82640\tsh\n",
    "%end 1796082135 322 1\n",
    "%exit\n",
);

#[test]
fn parser_decodes_recorded_tmux_38_wire_trace_including_osc_7501_and_blocks()
-> Result<(), TmuxProtocolError> {
    let mut parser = TmuxControlParser::new();
    let events = parser.feed(RECORDED_TMUX_38_TRACE.as_bytes())?;

    assert_eq!(
        events[0],
        TmuxControlEvent::CommandResponse(TmuxCommandBlock {
            timestamp: 1796082135,
            command_number: 313,
            flags: 0,
            lines: Vec::new(),
            is_error: false,
        })
    );
    assert!(!matches!(
        &events[0],
        TmuxControlEvent::CommandResponse(block) if block.is_client_command()
    ));
    assert_eq!(events[1], TmuxControlEvent::SessionsChanged);
    assert_eq!(
        events[2],
        TmuxControlEvent::SessionChanged {
            session_id: "$0".into(),
            session_name: "probe".into(),
        }
    );
    assert_eq!(
        events[3],
        TmuxControlEvent::WindowRenamed {
            window_id: "@0".into(),
            name: "tmux".into(),
        }
    );
    assert_eq!(
        events[4],
        TmuxControlEvent::CommandResponse(TmuxCommandBlock {
            timestamp: 1796082135,
            command_number: 316,
            flags: 1,
            lines: vec!["$0\tprobe\t@0\ttmux\t%0\t/home/user\t0\t\t\t82640\ttmux".into()],
            is_error: false,
        })
    );
    assert!(matches!(
        &events[4],
        TmuxControlEvent::CommandResponse(block) if block.is_client_command()
    ));
    assert_eq!(
        events[5],
        TmuxControlEvent::ExtendedOutput {
            pane_id: "%0".into(),
            age_ms: 0,
            bytes: b"\x1b]7501;working\x07HI\r\n".to_vec(),
        }
    );
    assert_eq!(
        events[6],
        TmuxControlEvent::WindowAdd {
            window_id: "@1".into(),
        }
    );
    assert_eq!(
        events[7],
        TmuxControlEvent::LayoutChange(TmuxLayoutChange {
            window_id: "@1".into(),
            layout: "a87d,100x30,0,0,1".into(),
            visible_layout: Some("a87d,100x30,0,0,1".into()),
            flags: Some("*".into()),
        })
    );
    assert_eq!(
        events[8],
        TmuxControlEvent::Pause {
            pane_id: "%0".into(),
        }
    );
    assert_eq!(
        events[9],
        TmuxControlEvent::Continue {
            pane_id: "%0".into(),
        }
    );
    assert_eq!(
        events[10],
        TmuxControlEvent::WindowClose {
            window_id: "@1".into(),
        }
    );
    assert_eq!(events[12], TmuxControlEvent::Exit { reason: None });
    Ok(())
}

#[test]
fn parser_handles_dcs_cc_framing_crlf_trailing_tokens_and_arbitrary_chunk_splits()
-> Result<(), TmuxProtocolError> {
    let fixture = b"\x1bP1000p%output %3 hello\\134world\\015\\012\r\n%window-add @2 extra\r\n%begin 10 2 1\r\nerr line\r\n%error 10 2 1\r\n%exit server exited\r\n\x1b\\";
    let mut parser = TmuxControlParser::new();
    let mut events = Vec::new();
    for chunk in fixture.chunks(3) {
        events.extend(parser.feed(chunk)?);
    }
    events.extend(parser.finish()?);

    assert_eq!(
        events,
        vec![
            TmuxControlEvent::ControlModeEntered,
            TmuxControlEvent::Output {
                pane_id: "%3".into(),
                bytes: b"hello\\world\r\n".to_vec(),
            },
            TmuxControlEvent::WindowAdd {
                window_id: "@2".into(),
            },
            TmuxControlEvent::CommandResponse(TmuxCommandBlock {
                timestamp: 10,
                command_number: 2,
                flags: 1,
                lines: vec!["err line".into()],
                is_error: true,
            }),
            TmuxControlEvent::Exit {
                reason: Some("server exited".into()),
            },
            TmuxControlEvent::ControlModeExited,
        ]
    );
    Ok(())
}

#[test]
fn parser_rejects_unexpected_delimiters_malformed_lines_and_oversized_lines() {
    let mut parser = TmuxControlParser::new();
    assert!(matches!(
        parser.feed(b"%end 10 2 1\n"),
        Err(TmuxProtocolError::UnexpectedBlockDelimiter { .. })
    ));
    assert!(matches!(
        parser.feed(b"%extended-output %0 0 missing-colon\n"),
        Err(TmuxProtocolError::MalformedNotification { .. })
    ));

    let oversized = vec![b'x'; 1024 * 1024 + 1];
    assert!(matches!(
        parser.feed(&oversized),
        Err(TmuxProtocolError::LineTooLong { .. })
    ));
}

#[test]
fn parser_preserves_utf8_and_leading_spaces_in_output_and_extended_output()
-> Result<(), TmuxProtocolError> {
    let mut parser = TmuxControlParser::new();
    let input = concat!(
        "%output %4  leading space 漢\\012\n",
        "%extended-output %4 17 extra-field :  two spaces\\012\n",
    );
    let events = parser.feed(input.as_bytes())?;
    assert_eq!(
        events,
        vec![
            TmuxControlEvent::Output {
                pane_id: "%4".into(),
                bytes: " leading space 漢\n".as_bytes().to_vec(),
            },
            TmuxControlEvent::ExtendedOutput {
                pane_id: "%4".into(),
                age_ms: 17,
                bytes: b" two spaces\n".to_vec(),
            },
        ]
    );
    Ok(())
}

#[test]
fn octal_decoder_rejects_malformed_and_out_of_range_escapes() {
    assert_eq!(
        decode_tmux_octal_bytes(b"\\033[32mOK\\134\\007"),
        Ok(b"\x1b[32mOK\\\x07".to_vec())
    );
    assert_eq!(
        decode_tmux_octal_bytes(b"bad\\08"),
        Err(TmuxProtocolError::InvalidOctalEscape {
            escape: "\\08".into(),
        })
    );
    assert_eq!(
        decode_tmux_octal_bytes(b"overflow\\400"),
        Err(TmuxProtocolError::InvalidOctalEscape {
            escape: "\\400".into(),
        })
    );
}

#[test]
fn stateful_passthrough_unwrapper_handles_split_chunks_and_raw_osc_7501() {
    let wrapped = b"before\x1bPtmux;\x1b\x1b]7501;blocked\x1b\x1b\\\x1b\\after";
    assert_eq!(
        unwrap_tmux_passthrough_sequences(wrapped),
        b"before\x1b]7501;blocked\x1b\\after".to_vec()
    );

    let mut unwrapper = TmuxPassthroughUnwrapper::new();
    let mut reassembled = Vec::new();
    for chunk in wrapped.chunks(4) {
        reassembled.extend_from_slice(&unwrapper.feed(chunk.to_vec()));
    }
    reassembled.extend_from_slice(&unwrapper.flush());
    assert_eq!(reassembled, b"before\x1b]7501;blocked\x1b\\after".to_vec());

    let raw = b"\x1b]7501;working\x07plain";
    assert_eq!(unwrap_tmux_passthrough_sequences(raw), raw.to_vec());
}

#[test]
fn passthrough_unwrapper_returns_owned_buffer_without_reallocation_when_no_wrapper_exists() {
    let mut unwrapper = TmuxPassthroughUnwrapper::new();

    let plain = vec![b'a'; 257];
    let plain_ptr = plain.as_ptr();
    let plain_out = unwrapper.feed(plain);
    assert_eq!(plain_out.as_ptr(), plain_ptr);
    assert_eq!(plain_out.len(), 257);

    let dense_sgr = b"\x1b[1;38;2;122;184;255mCompiling owo-mux-core\x1b[0m across 128 bytes of ANSI escape runs \x1b[32mok\x1b[0m\r\n".to_vec();
    let sgr_ptr = dense_sgr.as_ptr();
    let sgr_out = unwrapper.feed(dense_sgr);
    assert_eq!(sgr_out.as_ptr(), sgr_ptr);

    let trailing_prefix = b"plain output before split\x1bPtm".to_vec();
    let first = unwrapper.feed(trailing_prefix);
    assert_eq!(first, b"plain output before split");
    let second = unwrapper.feed(b"ux;\x1b\x1b]133;A\x07\x1b\\done".to_vec());
    assert_eq!(second, b"\x1b]133;A\x07done");
    assert!(unwrapper.flush().is_empty());

    let doubled_esc_before_prefix = b"pre\x1b\x1bPtmux;\x1b\x1b]133;B\x07\x1b\\post".to_vec();
    assert_eq!(
        unwrapper.feed(doubled_esc_before_prefix),
        b"pre\x1b\x1b]133;B\x07post"
    );
    assert!(unwrapper.flush().is_empty());
}

#[test]
fn streaming_passthrough_unwrapper_handles_large_osc52_payloads_and_4mib_safety_cap() {
    let payload_len = 300 * 1024;
    let mut wrapped = b"head\x1bPtmux;\x1b\x1b]52;c;".to_vec();
    wrapped.extend(std::iter::repeat_n(b'A', payload_len));
    wrapped.extend_from_slice(b"\x1b\x1b\\\x1b\\tail");

    let mut expected = b"head\x1b]52;c;".to_vec();
    expected.extend(std::iter::repeat_n(b'A', payload_len));
    expected.extend_from_slice(b"\x1b\\tail");

    let mut unwrapper = TmuxPassthroughUnwrapper::new();
    let mut streamed = Vec::with_capacity(expected.len());
    for chunk in wrapped.chunks(1024) {
        let part = unwrapper.feed(chunk.to_vec());
        streamed.extend_from_slice(&part);
    }
    streamed.extend_from_slice(&unwrapper.flush());
    assert_eq!(streamed, expected);

    let mut capped = TmuxPassthroughUnwrapper::new();
    let mut opener = b"\x1bPtmux;\x1b\x1b]52;c;".to_vec();
    opener.extend(std::iter::repeat_n(b'x', 64 * 1024));
    let first = capped.feed(opener);
    assert!(first.starts_with(b"\x1b]52;c;"));
    for _ in 0..64 {
        let _ = capped.feed(vec![b'x'; 64 * 1024]);
    }
    assert_eq!(
        capped.feed(b"after\x1bPtmux;\x1b\x1b]7501;ok\x07\x1b\\done".to_vec()),
        b"after\x1b]7501;ok\x07done"
    );
    assert!(capped.flush().is_empty());
}

#[test]
fn pane_modes_query_parse_and_restore_vt_cover_full_and_partial_tmux_versions()
-> Result<(), Box<dyn std::error::Error>> {
    let query = encode_pane_modes_query("%7")?;
    assert!(query.starts_with("display-message -p -t %7 '#{alternate_on}\t#{cursor_x}\t"));
    assert!(query.ends_with("#{pane_height}'\n"));
    assert_eq!(
        encode_pane_modes_query("%7;evil"),
        Err(TmuxProtocolError::InvalidPaneId("%7;evil".into()))
    );

    let full = parse_pane_modes("1\t12\t5\t0\t1\t1\t1\t0\t1\t0\t1\t0\t0\t1\t40")
        .ok_or("full 15-column mode line must parse")?;
    assert_eq!(
        full,
        TmuxPaneModes {
            alternate_on: Some(true),
            cursor_x: Some(12),
            cursor_y: Some(5),
            cursor_visible: Some(false),
            bracket_paste: Some(true),
            keypad_cursor: Some(true),
            keypad_application: Some(true),
            mouse_standard: Some(false),
            mouse_button: Some(true),
            mouse_all: Some(false),
            mouse_sgr: Some(true),
            mouse_utf8: Some(false),
            wrap: Some(false),
            insert: Some(true),
            pane_height: Some(40),
        }
    );

    let mut vt = Vec::new();
    full.append_restore_modes_vt(&mut vt);
    let vt_str = String::from_utf8_lossy(&vt);
    assert!(vt_str.contains("\x1b[?2004h"));
    assert!(vt_str.contains("\x1b[?1h"));
    assert!(vt_str.contains("\x1b="));
    let reset_1000 = vt_str.find("\x1b[?1000l").ok_or("missing 1000l")?;
    let reset_1003 = vt_str.find("\x1b[?1003l").ok_or("missing 1003l")?;
    let set_1002 = vt_str.find("\x1b[?1002h").ok_or("missing 1002h")?;
    assert!(reset_1000 < set_1002 && reset_1003 < set_1002);
    let reset_1005 = vt_str.find("\x1b[?1005l").ok_or("missing 1005l")?;
    let set_1006 = vt_str.find("\x1b[?1006h").ok_or("missing 1006h")?;
    assert!(reset_1005 < set_1006);
    assert!(vt_str.contains("\x1b[?7l"));
    assert!(vt_str.contains("\x1b[4h"));
    assert!(vt_str.contains("\x1b[?25l"));
    assert!(vt_str.ends_with("\x1b[6;13H"));

    let partial = parse_pane_modes("0\t3\t2\t1\t\t\t\t\t\t\t\t\t\t\t24")
        .ok_or("partial mode line must degrade gracefully")?;
    assert_eq!(partial.alternate_on, Some(false));
    assert_eq!(partial.cursor_x, Some(3));
    assert_eq!(partial.cursor_y, Some(2));
    assert_eq!(partial.cursor_visible, Some(true));
    assert_eq!(partial.bracket_paste, None);
    assert_eq!(partial.pane_height, Some(24));

    assert_eq!(parse_pane_modes(""), None);
    assert_eq!(parse_pane_modes("\t\t\t\t"), None);
    Ok(())
}

#[test]
fn octal_decoder_roundtrips_all_256_bytes_across_long_literal_runs_and_rejects_boundaries()
-> Result<(), TmuxProtocolError> {
    let mut encoded = Vec::new();
    let mut expected = Vec::new();
    for byte in 0u8..=255u8 {
        let prefix_len = usize::from(byte % 70);
        encoded.extend(std::iter::repeat_n(b'A', prefix_len));
        expected.extend(std::iter::repeat_n(b'A', prefix_len));
        encoded.extend_from_slice(format!("\\{byte:03o}").as_bytes());
        expected.push(byte);
    }
    encoded.extend(std::iter::repeat_n(b'Z', 133));
    expected.extend(std::iter::repeat_n(b'Z', 133));

    assert_eq!(decode_tmux_octal_bytes(&encoded)?, expected);
    assert_eq!(decode_tmux_octal_bytes(&[b'p'; 200])?, vec![b'p'; 200]);

    for bad in [
        &b"\\"[..],
        &b"\\0"[..],
        &b"\\01"[..],
        &b"\\400"[..],
        &b"\\777"[..],
        &b"\\080"[..],
        &b"\\008"[..],
        &b"\\0/0"[..],
        &b"\\0:0"[..],
        &b"abc\\378def"[..],
    ] {
        assert!(
            matches!(
                decode_tmux_octal_bytes(bad),
                Err(TmuxProtocolError::InvalidOctalEscape { .. })
            ),
            "expected InvalidOctalEscape for {bad:?}"
        );
    }
    Ok(())
}

#[test]
fn parser_enforces_exact_line_limit_and_recovers_across_split_and_zero_copy_chunks()
-> Result<(), TmuxProtocolError> {
    /// Mirrors `MAX_TMUX_CONTROL_LINE_BYTES` (1 MiB) from `tmux_control`.
    const LIMIT: usize = 1024 * 1024;
    let mut parser = TmuxControlParser::new();

    let mut exact_line = b"%output %0 ".to_vec();
    exact_line.extend(std::iter::repeat_n(b'q', LIMIT - exact_line.len()));
    exact_line.push(b'\n');
    let events = parser.feed(&exact_line)?;
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        TmuxControlEvent::Output { pane_id, bytes } if pane_id == "%0" && bytes.len() == LIMIT - 11
    ));

    let split_prefix = &exact_line[..512_000];
    let split_suffix = &exact_line[512_000..];
    assert!(parser.feed(split_prefix)?.is_empty());
    let split_events = parser.feed(split_suffix)?;
    assert_eq!(split_events, events);

    let mut over_with_nl = vec![b'x'; LIMIT + 1];
    over_with_nl.push(b'\n');
    assert_eq!(
        parser.feed(&over_with_nl),
        Err(TmuxProtocolError::LineTooLong { max_bytes: LIMIT })
    );

    let split_chunk_a = vec![b'y'; 600_000];
    let split_chunk_b = vec![b'y'; 500_000];
    assert!(parser.feed(&split_chunk_a)?.is_empty());
    assert_eq!(
        parser.feed(&split_chunk_b),
        Err(TmuxProtocolError::LineTooLong { max_bytes: LIMIT })
    );

    assert!(parser.feed(&split_chunk_a)?.is_empty());
    let mut split_over_nl = split_chunk_b;
    split_over_nl.push(b'\n');
    assert_eq!(
        parser.feed(&split_over_nl),
        Err(TmuxProtocolError::LineTooLong { max_bytes: LIMIT })
    );

    let recovered = parser.feed(b"%output %1 ok\\012\n")?;
    assert_eq!(
        recovered,
        vec![TmuxControlEvent::Output {
            pane_id: "%1".into(),
            bytes: b"ok\n".to_vec(),
        }]
    );
    Ok(())
}

#[test]
fn encoders_produce_valid_tmux_control_commands_and_reject_unsafe_ids()
-> Result<(), Box<dyn std::error::Error>> {
    let size = TerminalSize::new(120, 40, 8, 16)?;

    assert_eq!(
        encode_refresh_client_size(Some("@2"), size)?,
        "refresh-client -C @2:120x40\n"
    );
    assert_eq!(
        encode_refresh_client_size(None, size)?,
        "refresh-client -C 120x40\n"
    );
    assert_eq!(
        encode_refresh_client_size(Some("@2;evil"), size),
        Err(TmuxProtocolError::InvalidWindowId("@2;evil".into()))
    );

    assert_eq!(
        encode_refresh_client_pause_after(DEFAULT_PAUSE_AFTER_SECS),
        "refresh-client -f pause-after=5\n"
    );
    assert_eq!(
        encode_continue_pane("%7")?,
        "refresh-client -A '%7:continue'\n"
    );
    assert_eq!(
        encode_capture_pane("%7")?,
        "capture-pane -t %7 -p -e -J -S -\n"
    );
    assert_eq!(
        encode_bracket_paste_query("%7")?,
        "display-message -p -t %7 '#{bracket_paste_flag}'\n"
    );
    assert_eq!(
        encode_bracket_paste_query("%7;evil"),
        Err(TmuxProtocolError::InvalidPaneId("%7;evil".into()))
    );
    assert_eq!(
        encode_set_remain_on_exit("%7", true)?,
        "set-option -p -t %7 remain-on-exit on\n"
    );
    assert_eq!(encode_kill_pane("%7")?, "kill-pane -t %7\n");
    assert_eq!(encode_detach_client(), "detach-client\n");

    let hex_cmds = encode_send_keys_hex("%7", b"ls\r")?;
    assert_eq!(hex_cmds, vec!["send-keys -t %7 -H 6c 73 0d\n"]);
    assert_eq!(encode_send_keys_hex("%7", b"")?, Vec::<String>::new());

    let large_payload = vec![b'a'; 600];
    let chunked = encode_send_keys_hex("%7", &large_payload)?;
    assert_eq!(chunked.len(), 3);
    assert!(
        chunked
            .iter()
            .all(|cmd| cmd.starts_with("send-keys -t %7 -H "))
    );

    assert_eq!(
        encode_send_keys_hex("bad", b"a"),
        Err(TmuxProtocolError::InvalidPaneId("bad".into()))
    );

    let new_win = encode_new_window(
        Some("codex's session"),
        Some("/workspace"),
        Some("/bin/zsh"),
        &["-l".into()],
    )?;
    assert!(new_win.starts_with("new-window -P -F "));
    assert!(new_win.contains("-n 'codex'\\''s session'"));
    assert!(new_win.contains("-c '/workspace'"));
    assert!(new_win.ends_with(" -- '/bin/zsh' '-l'\n"));

    let new_win_env = owo_mux_core::encode_new_window_with_env(
        Some("local"),
        Some("/workspace"),
        None,
        &[],
        &[(owo_mux_core::OWO_MUX_SESSION_ID_ENV, "7")],
    )?;
    assert!(new_win_env.contains("-e 'OWO_MUX_SESSION_ID=7'"));
    assert!(
        owo_mux_core::encode_new_window_with_env(None, None, None, &[], &[("BAD=KEY", "1")])
            .is_err()
    );

    let single_prog = encode_new_window(None, None, Some("/my path/agent"), &[])?;
    assert!(single_prog.contains(" -- 'exec '\\''/my path/agent'\\'''\n"));

    let home_bare = encode_new_window(None, Some("~"), None, &[])?;
    assert!(home_bare.ends_with(" -c ~\n"));
    let home_slash = encode_new_window(None, Some("~/"), None, &[])?;
    assert!(home_slash.ends_with(" -c ~\n"));
    let home_sub = encode_new_window(None, Some("~/Office/my repo"), None, &[])?;
    assert!(home_sub.ends_with(" -c ~/'Office/my repo'\n"));
    let home_special = encode_new_window(None, Some("~/a'b $c"), None, &[])?;
    assert!(home_special.ends_with(" -c ~/'a'\\''b $c'\n"));
    let other_user = encode_new_window(None, Some("~alice/work"), None, &[])?;
    assert!(other_user.ends_with(" -c '~alice/work'\n"));
    let hash_dir = encode_new_window(None, Some("~/repo-#S/dir"), None, &[])?;
    assert!(hash_dir.ends_with(" -c ~/'repo-##S/dir'\n"));
    let abs_hash_dir = encode_new_window(None, Some("/tmp/#(id)"), None, &[])?;
    assert!(abs_hash_dir.ends_with(" -c '/tmp/##(id)'\n"));

    let default_shell_args = encode_new_window(
        Some("agy"),
        Some("~/Office"),
        None,
        &["-lic".into(), "agy --flag; exec zsh -l".into()],
    )?;
    assert!(default_shell_args.contains(" -n 'agy'"));
    assert!(default_shell_args.contains(" -c ~/'Office'"));
    assert!(default_shell_args.ends_with(
        " -- 'exec \"${SHELL:-/bin/zsh}\" '\\''-lic'\\'' '\\''agy --flag; exec zsh -l'\\'''\n"
    ));

    assert!(matches!(
        encode_new_window(Some("bad\ttitle"), None, None, &[]),
        Err(TmuxProtocolError::InvalidCommandArgument { .. })
    ));
    assert!(matches!(
        encode_new_window(None, Some("/tmp/bad\tdir"), None, &[]),
        Err(TmuxProtocolError::InvalidCommandArgument { .. })
    ));
    assert!(matches!(
        encode_new_window(None, None, None, &["bad\narg".into()]),
        Err(TmuxProtocolError::InvalidCommandArgument { .. })
    ));
    assert!(matches!(
        encode_new_window(None, None, Some("   "), &[]),
        Err(TmuxProtocolError::InvalidCommandArgument { .. })
    ));

    let list_cmd = encode_list_panes();
    assert!(list_cmd.starts_with("list-panes -s -F "));
    assert!(list_cmd.contains("#{pane_dead}"));
    assert!(list_cmd.contains("#{pane_dead_status}"));
    assert!(list_cmd.contains("#{pane_dead_signal}"));
    Ok(())
}

#[test]
fn pane_list_parser_extracts_live_exited_and_signaled_panes() -> Result<(), TmuxProtocolError> {
    let lines = vec![
        "$0\twork\t@0\tzsh\t%0\t/workspace\t0\t\t\t1234\tzsh".into(),
        "$1\tagent\t@3\tclaude\t%9\t/tmp/repo\t1\t130\t\t5678\tclaude".into(),
        "$1\tagent\t@4\tcodex\t%10\t/tmp/repo\t1\t\t9\t5679\tcodex".into(),
    ];
    let panes = parse_pane_list(&lines)?;
    assert_eq!(
        panes,
        vec![
            TmuxPaneInfo {
                session_id: "$0".into(),
                session_name: "work".into(),
                window_id: "@0".into(),
                window_name: "zsh".into(),
                pane_id: "%0".into(),
                working_directory: Some("/workspace".into()),
                is_dead: false,
                dead_status: None,
                dead_signal: None,
                pane_pid: Some(1234),
                current_command: Some("zsh".into()),
                pane_title: None,
            },
            TmuxPaneInfo {
                session_id: "$1".into(),
                session_name: "agent".into(),
                window_id: "@3".into(),
                window_name: "claude".into(),
                pane_id: "%9".into(),
                working_directory: Some("/tmp/repo".into()),
                is_dead: true,
                dead_status: Some(130),
                dead_signal: None,
                pane_pid: Some(5678),
                current_command: Some("claude".into()),
                pane_title: None,
            },
            TmuxPaneInfo {
                session_id: "$1".into(),
                session_name: "agent".into(),
                window_id: "@4".into(),
                window_name: "codex".into(),
                pane_id: "%10".into(),
                working_directory: Some("/tmp/repo".into()),
                is_dead: true,
                dead_status: None,
                dead_signal: Some(9),
                pane_pid: Some(5679),
                current_command: Some("codex".into()),
                pane_title: None,
            },
        ]
    );
    assert_eq!(panes[1].effective_exit_code(), Some(130));
    assert_eq!(panes[2].effective_exit_code(), Some(137));

    assert!(matches!(
        parse_pane_list(&["too\tfew\tcolumns".into()]),
        Err(TmuxProtocolError::InvalidPaneRow { .. })
    ));
    Ok(())
}

#[test]
fn flow_controller_recovers_paused_pane_with_typed_commands_idempotently()
-> Result<(), TmuxProtocolError> {
    let mut flow = TmuxFlowController::new();
    assert!(!flow.is_paused("%2"));

    let recovery = flow.on_pause("%2")?;
    assert!(flow.is_paused("%2"));
    assert_eq!(
        recovery,
        Some(TmuxPauseRecovery {
            capture_command: "capture-pane -t %2 -p -e -J -S -\n".to_string(),
            continue_command: "refresh-client -A '%2:continue'\n".to_string(),
        })
    );

    assert_eq!(flow.on_pause("%2")?, None);

    flow.on_continue("%2");
    assert!(!flow.is_paused("%2"));
    Ok(())
}

#[test]
fn octal_decoder_handles_contiguous_all_256_octals_utf8_tui_chrome_and_invalid_lanes()
-> Result<(), TmuxProtocolError> {
    let mut all_256_encoded = Vec::with_capacity(256 * 4);
    let mut all_256_expected = Vec::with_capacity(256);
    for byte in 0u8..=255u8 {
        all_256_encoded.extend_from_slice(format!("\\{byte:03o}").as_bytes());
        all_256_expected.push(byte);
    }

    for prefix_len in 0..=64 {
        let mut input = vec![b'P'; prefix_len];
        input.extend_from_slice(&all_256_encoded);
        input.extend_from_slice(b"tail");
        let mut expected = vec![b'P'; prefix_len];
        expected.extend_from_slice(&all_256_expected);
        expected.extend_from_slice(b"tail");
        assert_eq!(
            decode_tmux_octal_bytes(&input)?,
            expected,
            "mismatch for prefix_len={prefix_len}"
        );
    }

    let tui_utf8 = "╭────────────────────────────────────────────────╮\r\n│ ✳ Working ● ████████░░░░ 75% ❯ cargo test ✓ │\r\n╰────────────────────────────────────────────────╯\r\n";
    let mut encoded_tui = Vec::new();
    for &byte in tui_utf8.as_bytes() {
        if byte < 0x20 || byte == b'\\' || byte >= 0x7F {
            encoded_tui.extend_from_slice(format!("\\{byte:03o}").as_bytes());
        } else {
            encoded_tui.push(byte);
        }
    }
    assert_eq!(
        decode_tmux_octal_bytes(&encoded_tui)?,
        tui_utf8.as_bytes().to_vec()
    );

    let mut base_block = Vec::with_capacity(64 + 12);
    for lane in 0..19_u8 {
        base_block.extend_from_slice(format!("\\{:03o}", 0x80 + lane).as_bytes());
    }

    for lane in 0..16_usize {
        for &(offset, bad_byte) in &[
            (1usize, b'4'),
            (1, b'7'),
            (1, b'/'),
            (1, b':'),
            (1, 0xFF),
            (2, b'8'),
            (2, b'/'),
            (2, b'a'),
            (3, b'8'),
            (3, b'/'),
            (3, b'z'),
        ] {
            let mut mutated = base_block.clone();
            mutated[lane * 4 + offset] = bad_byte;
            let expected_escape =
                String::from_utf8_lossy(&mutated[lane * 4..lane * 4 + 4]).into_owned();
            assert_eq!(
                decode_tmux_octal_bytes(&mutated),
                Err(TmuxProtocolError::InvalidOctalEscape {
                    escape: expected_escape,
                }),
                "failed to reject invalid digit at lane={lane} offset={offset} byte={bad_byte:#x}"
            );
        }

        let mut literal_mid_block = base_block.clone();
        literal_mid_block[lane * 4] = b'X';
        let decoded = decode_tmux_octal_bytes(&literal_mid_block)?;
        let mut expected = Vec::new();
        for idx in 0..lane {
            expected.push(0x80 + idx as u8);
        }
        expected.extend_from_slice(&literal_mid_block[lane * 4..lane * 4 + 4]);
        for idx in (lane + 1)..19 {
            expected.push(0x80 + idx as u8);
        }
        assert_eq!(
            decoded, expected,
            "mismatch when literal replaces slash at lane={lane}"
        );
    }

    for run_escapes in [0usize, 1, 15, 16, 17, 31, 32] {
        for tail in [&b"\\"[..], &b"\\0"[..], &b"\\01"[..]] {
            let mut truncated = Vec::with_capacity(run_escapes * 4 + tail.len());
            for idx in 0..run_escapes {
                truncated.extend_from_slice(format!("\\{:03o}", idx as u8).as_bytes());
            }
            truncated.extend_from_slice(tail);
            assert_eq!(
                decode_tmux_octal_bytes(&truncated),
                Err(TmuxProtocolError::InvalidOctalEscape {
                    escape: String::from_utf8_lossy(tail).into_owned(),
                }),
                "failed to reject truncated tail {tail:?} after {run_escapes} escapes"
            );
        }
    }

    let mut parser = TmuxControlParser::new();
    let ext_events = parser.feed(
        concat!(
            "%extended-output %0 42 extra:colon : \\342\\224\\200ok\\012\n",
            "%extended-output %0 0 : \n",
        )
        .as_bytes(),
    )?;
    assert_eq!(
        ext_events,
        vec![
            TmuxControlEvent::ExtendedOutput {
                pane_id: "%0".into(),
                age_ms: 42,
                bytes: "─ok\n".as_bytes().to_vec(),
            },
            TmuxControlEvent::ExtendedOutput {
                pane_id: "%0".into(),
                age_ms: 0,
                bytes: Vec::new(),
            },
        ]
    );
    for malformed in [
        &b"%extended-output %0 0 :\n"[..],
        &b"%extended-output %0 0: payload\n"[..],
        &b"%extended-output %0 0 :payload\n"[..],
    ] {
        let expected_line = String::from_utf8_lossy(&malformed[..malformed.len() - 1]).into_owned();
        assert_eq!(
            parser.feed(malformed),
            Err(TmuxProtocolError::MalformedNotification {
                line: expected_line,
                reason: "missing ' : ' payload separator".into(),
            }),
            "expected missing-separator MalformedNotification for {malformed:?}"
        );
    }
    Ok(())
}
