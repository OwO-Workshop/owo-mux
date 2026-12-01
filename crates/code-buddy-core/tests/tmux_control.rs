use code_buddy_core::{
    DEFAULT_PAUSE_AFTER_SECS, TerminalSize, TmuxCommandBlock, TmuxControlEvent, TmuxControlParser,
    TmuxFlowController, TmuxLayoutChange, TmuxPaneInfo, TmuxProtocolError, decode_tmux_octal_bytes,
    encode_capture_pane, encode_continue_pane, encode_detach_client, encode_kill_pane,
    encode_list_panes, encode_new_window, encode_refresh_client_pause_after,
    encode_refresh_client_size, encode_send_keys_hex, encode_set_remain_on_exit, parse_pane_list,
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
    "$0\tprobe\t@0\ttmux\t%0\t/Users/constdecimalserrno\t0\t\t82640\ttmux\n",
    "%end 1796082135 316 1\n",
    "%extended-output %0 0 : \\033]7501;working\\007HI\\015\\012\n",
    "%window-add @1\n",
    "%layout-change @1 a87d,100x30,0,0,1 a87d,100x30,0,0,1 *\n",
    "%pause %0\n",
    "%continue %0\n",
    "%window-close @1\n",
    "%begin 1796082135 322 1\n",
    "$0\tprobe\t@0\tsh[dead]\t%0\t/Users/constdecimalserrno\t1\t4\t82640\tsh\n",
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
            lines: vec![
                "$0\tprobe\t@0\ttmux\t%0\t/Users/constdecimalserrno\t0\t\t82640\ttmux".into()
            ],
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
fn parser_handles_dcs_cc_framing_crlf_and_arbitrary_byte_chunk_splits()
-> Result<(), TmuxProtocolError> {
    let fixture = b"\x1bP1000p%output %3 hello\\134world\\015\\012\r\n%begin 10 2 1\r\nerr line\r\n%error 10 2 1\r\n%exit server exited\r\n\x1b\\";
    let mut parser = TmuxControlParser::new();
    let mut events = Vec::new();
    // Feed 3 bytes at a time to stress line framing and DCS boundary splits.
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
fn unwrap_tmux_passthrough_extracts_wrapped_osc_7501_and_keeps_raw_bytes() {
    let wrapped = b"before\x1bPtmux;\x1b\x1b]7501;blocked\x1b\x1b\\\x1b\\after";
    assert_eq!(
        unwrap_tmux_passthrough_sequences(wrapped),
        b"before\x1b]7501;blocked\x1b\\after".to_vec()
    );

    let raw = b"\x1b]7501;working\x07plain";
    assert_eq!(unwrap_tmux_passthrough_sequences(raw), raw.to_vec());
}

#[test]
fn encoders_produce_valid_tmux_control_commands_and_reject_unsafe_ids()
-> Result<(), TmuxProtocolError> {
    let size = TerminalSize::new(120, 40, 8, 16)
        .map_err(|_| TmuxProtocolError::InvalidTerminalSize { cols: 0, rows: 0 })?;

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
        encode_set_remain_on_exit("%7", true)?,
        "set-option -p -t %7 remain-on-exit on\n"
    );
    assert_eq!(encode_kill_pane("%7")?, "kill-pane -t %7\n");
    assert_eq!(encode_detach_client(), "detach-client\n");

    let hex_cmds = encode_send_keys_hex("%7", b"ls\r")?;
    assert_eq!(hex_cmds, vec!["send-keys -t %7 -H 6c 73 0d\n"]);
    assert_eq!(encode_send_keys_hex("%7", b"")?, Vec::<String>::new());

    // Large payload must split cleanly into multiple send-keys -H commands.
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
        Some("/Volumes/Tabletop/Office"),
        Some("/bin/zsh"),
        &["-l".into()],
    )?;
    assert!(new_win.starts_with("new-window -P -F "));
    assert!(new_win.contains("-n 'codex'\\''s session'"));
    assert!(new_win.contains("-c '/Volumes/Tabletop/Office'"));
    assert!(new_win.ends_with(" '/bin/zsh' '-l'\n"));

    let list_cmd = encode_list_panes();
    assert!(list_cmd.contains("#{pane_dead}"));
    assert!(list_cmd.contains("#{pane_dead_status}"));
    Ok(())
}

#[test]
fn pane_list_parser_extracts_live_and_dead_panes_with_exit_status() -> Result<(), TmuxProtocolError>
{
    let lines = vec![
        "$0\twork\t@0\tzsh\t%0\t/Volumes/Tabletop\t0\t\t1234\tzsh".into(),
        "$1\tagent\t@3\tclaude\t%9\t/tmp/repo\t1\t130\t5678\tclaude".into(),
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
                working_directory: Some("/Volumes/Tabletop".into()),
                is_dead: false,
                dead_status: None,
                pane_pid: Some(1234),
                current_command: Some("zsh".into()),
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
                pane_pid: Some(5678),
                current_command: Some("claude".into()),
            },
        ]
    );
    Ok(())
}

#[test]
fn flow_controller_recovers_paused_pane_with_capture_and_continue_idempotently()
-> Result<(), TmuxProtocolError> {
    let mut flow = TmuxFlowController::new(DEFAULT_PAUSE_AFTER_SECS);
    assert_eq!(flow.pause_after_secs(), 5);
    assert!(!flow.is_paused("%2"));

    let cmds = flow.on_pause("%2")?;
    assert!(flow.is_paused("%2"));
    assert_eq!(
        cmds,
        vec![
            "capture-pane -t %2 -p -e -J -S -\n".to_string(),
            "refresh-client -A '%2:continue'\n".to_string(),
        ]
    );

    // Duplicate %pause while recovery is already in flight must not flood commands.
    assert_eq!(flow.on_pause("%2")?, Vec::<String>::new());

    flow.on_continue("%2");
    assert!(!flow.is_paused("%2"));
    Ok(())
}
