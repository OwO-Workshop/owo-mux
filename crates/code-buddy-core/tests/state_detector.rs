#![cfg(feature = "sim")]

use code_buddy_core::{
    CockpitRuntime, CoreError, FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE, Host, HostId, KeyModifiers,
    OSC_7501_CAPABILITY_RESPONSE, OscSignalScanner, POST_ENTER_GRACE_MS, ProgramStatusEvent,
    ProgramStatusState, SILENCE_DEBOUNCE_MS, SessionProcessLiveness, SessionStateDetector,
    SessionStatus, ShellIntegrationEvent, SimSessionBackend, SimTerminalBackend, TerminalBackend,
    TerminalEvent, TerminalKeyInput, TerminalProgressState, TerminalSize,
};

fn build_sim_runtime() -> Result<CockpitRuntime<SimSessionBackend, SimTerminalBackend>, CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    Ok(CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
    ))
}

#[test]
fn terminal_answers_osc_7501_query_and_parses_chunked_status_updates() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    // Feed OSC 7501 startup query split byte-by-byte across chunks (ST = ESC \).
    for byte in b"\x1b]7501;?\x1b\\" {
        terminal.feed_bytes(&[*byte])?;
    }
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec()
        )]
    );

    // BEL-terminated query split across chunks also replies without emitting a spurious Bell.
    terminal.feed_bytes(b"\x1b]7501;?")?;
    terminal.feed_bytes(b"\x07")?;
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec()
        )]
    );

    // Structured OSC 7501 updates: working, blocked (base64 msg), idle, and short plain-text msg ("Go").
    terminal.feed_bytes(
        b"\x1b]7501;state=working:progress=42\x1b\\\x1b]7501;state=blocked:kind=permission:msg=QWxsb3cgY2FyZ28gdGVzdD8=\x07\x1b]7501;state=idle\x07\x1b]7501;state=blocked:msg=Go\x07",
    )?;
    assert_eq!(
        terminal.drain_events(),
        vec![
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: Some(42),
                message: None,
            }),
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: Some("permission".into()),
                progress: None,
                message: Some("Allow cargo test?".into()),
            }),
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Idle,
                kind: None,
                progress: None,
                message: None,
            }),
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: None,
                progress: None,
                message: Some("Go".into()),
            }),
        ]
    );
    Ok(())
}

#[test]
fn terminal_unwraps_tmux_dcs_passthrough_and_survives_oversized_osc() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    // Oversized OSC ending with doubled ESC before ST must still terminate cleanly.
    let mut oversized = b"\x1b]7501;state=".to_vec();
    oversized.extend(std::iter::repeat_n(b'a', 12_000));
    oversized.extend_from_slice(b"\x1b\x1b\\");
    oversized.extend_from_slice(b"\x1bPtmux;\x1b\x1b]7501;state=blocked:kind=auth\x07\x1b\\");
    terminal.feed_bytes(&oversized)?;

    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::ProgramStatus(ProgramStatusEvent {
            state: ProgramStatusState::Blocked,
            kind: Some("auth".into()),
            progress: None,
            message: None,
        })]
    );
    Ok(())
}

#[test]
fn terminal_parses_osc_9_9_4_777_133_and_decset_1004_modes_in_stream_order() -> Result<(), CoreError>
{
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    assert!(!terminal.focus_reporting_enabled()?);
    terminal.feed_bytes(b"\x1b[?1004h")?;
    assert!(terminal.focus_reporting_enabled()?);
    terminal.feed_bytes(b"\x1b[?1004l")?;
    assert!(!terminal.focus_reporting_enabled()?);

    // OSC 9;9;<pwd> is a CWD update, NOT a desktop notification.
    terminal.feed_bytes(
        b"\x1b]9;9;/Users/dev\x07\x1b]133;C\x07\x1b]9;Codex finished\x07\x07\x1b]9;4;4;60\x07\x1b]777;notify;Codex;Approval needed\x1b\\\x1b]133;D;2\x1b\\",
    )?;
    assert_eq!(
        terminal.drain_events(),
        vec![
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            TerminalEvent::DesktopNotification {
                title: String::new(),
                body: "Codex finished".into(),
            },
            TerminalEvent::Bell,
            TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(60),
            },
            TerminalEvent::DesktopNotification {
                title: "Codex".into(),
                body: "Approval needed".into(),
            },
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(2),
            }),
        ]
    );
    Ok(())
}

#[test]
fn detector_maps_osc_7501_lifecycle_done_to_idle_and_fallback_bel_precedence() {
    let mut detector = SessionStateDetector::new(false);

    // Working holds Running even past silence debounce.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
            1_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(detector.on_tick(100_000), SessionStatus::Running);

    // Stray BEL while OSC 7501 is actively Working must not falsely flip to NeedsAttention.
    assert_eq!(
        detector.on_terminal_event(&TerminalEvent::Bell, 100_500),
        SessionStatus::Running
    );

    // Unfocused done -> idle + fallback BEL preserves unread completion until focused -> Stopped.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Done,
                kind: None,
                progress: None,
                message: None,
            }),
            101_000,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Idle,
                kind: None,
                progress: None,
                message: None,
            }),
            101_100,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        detector.on_terminal_event(&TerminalEvent::Bell, 101_200),
        SessionStatus::NeedsAttention
    );
    assert_eq!(detector.on_focus_changed(true), SessionStatus::Stopped);

    // Focused working -> idle goes straight to Stopped; blocked -> NeedsAttention; error -> Error.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
            102_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Idle,
                kind: None,
                progress: None,
                message: None,
            }),
            103_000,
        ),
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: Some("permission".into()),
                progress: None,
                message: Some("Run rm?".into()),
            }),
            104_000,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Error,
                kind: None,
                progress: None,
                message: Some("API timeout".into()),
            }),
            105_000,
        ),
        SessionStatus::Error
    );

    // Clear relinquishes Layer 1 authority.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Clear,
                kind: None,
                progress: None,
                message: None,
            }),
            106_000,
        ),
        SessionStatus::Running
    );
}

#[test]
fn detector_handles_osc_9_4_notifications_133_and_bel_focus_rules() {
    let mut focused = SessionStateDetector::new(true);
    let mut background = SessionStateDetector::new(false);

    // BEL and DesktopNotification only flag unfocused Sessions.
    assert_eq!(
        focused.on_terminal_event(&TerminalEvent::Bell, 1_000),
        SessionStatus::Running
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::DesktopNotification {
                title: "Codex".into(),
                body: "Done".into(),
            },
            1_100,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        background.on_terminal_event(
            &TerminalEvent::DesktopNotification {
                title: "Codex".into(),
                body: "Approval".into(),
            },
            1_100,
        ),
        SessionStatus::NeedsAttention
    );

    // OSC 9;4 progress states map cleanly, and Remove clears Pause/Error too.
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Indeterminate,
                progress: None,
            },
            2_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(50),
            },
            2_100,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Remove,
                progress: None,
            },
            2_150,
        ),
        SessionStatus::Stopped
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Error,
                progress: None,
            },
            2_200,
        ),
        SessionStatus::Error
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Remove,
                progress: None,
            },
            2_250,
        ),
        SessionStatus::Stopped
    );

    // User input after OSC 9;4 Pause clears progress_active so silence debounce can still fire.
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(40),
            },
            2_300,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(focused.on_user_input(b"y", 2_400), SessionStatus::Running);
    assert_eq!(focused.on_output_bytes(32, 2_500), SessionStatus::Running);
    assert_eq!(
        focused.on_tick(2_500 + SILENCE_DEBOUNCE_MS),
        SessionStatus::NeedsAttention
    );

    // OSC 133 C -> Running, D;0 -> Stopped (focused) / NeedsAttention (background), D;1 -> Error.
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            10_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(1),
            }),
            10_100,
        ),
        SessionStatus::Error
    );
    assert_eq!(
        background.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            10_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        background.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(0),
            }),
            10_100,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(background.on_focus_changed(true), SessionStatus::Stopped);
}

#[test]
fn detector_silence_debounce_recovery_post_enter_grace_and_idle_shell_guards() {
    // Brand-new unfocused idle shell printing a prompt must NOT trigger a false NeedsAttention alert.
    let mut idle_shell = SessionStateDetector::new(false);
    assert_eq!(
        idle_shell.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: false,
            },
            500,
        ),
        SessionStatus::Running
    );
    assert_eq!(idle_shell.on_output_bytes(48, 600), SessionStatus::Running);
    assert_eq!(
        idle_shell.on_tick(600 + SILENCE_DEBOUNCE_MS + 5_000),
        SessionStatus::Running
    );

    // Active foreground agent silence boundaries + recovery on renewed output burst.
    let mut detector = SessionStateDetector::new(true);
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
            },
            1_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(detector.on_output_bytes(64, 1_000), SessionStatus::Running);

    // Boundary on both sides of SILENCE_DEBOUNCE_MS (PROG-020).
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS),
        SessionStatus::NeedsAttention
    );

    // Renewed output burst clears Layer 3 silence NeedsAttention back to Running (no sticky amber).
    assert_eq!(detector.on_output_bytes(64, 6_000), SessionStatus::Running);

    // Pressing Enter starts POST_ENTER_GRACE_MS so silent LLM thinking stays Running.
    let enter_at = 10_000;
    assert_eq!(
        detector.on_user_input(b"\r", enter_at),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(enter_at + POST_ENTER_GRACE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(enter_at + POST_ENTER_GRACE_MS),
        SessionStatus::NeedsAttention
    );

    // Foreground job exiting back to login shell transitions to Stopped.
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: false,
            },
            40_000,
        ),
        SessionStatus::Stopped
    );
}

#[test]
fn runtime_preserves_stopped_on_same_chunk_prompt_and_resizes_live_stopped_sessions()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    // Single PTY read containing OSC 133;D;0 + prompt markers + prompt text (>16 bytes) must stay Stopped.
    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]133;C\x07compiling...\r\n\x1b]133;D;0\x07\x1b]133;A\x07dev@mbp ~/code % \x1b]133;B\x07".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.status),
        Some(SessionStatus::Stopped)
    );

    // A live Stopped session must still receive PTY resize_session updates.
    let resized = TerminalSize::new(120, 40, 8, 16)?;
    runtime.resize_viewport(resized)?;
    assert_eq!(
        runtime.session_backend().recorded_size(session_id),
        Some(resized)
    );

    // Once the PTY actually exits, further resizes skip resize_session.
    runtime
        .session_backend_mut()
        .push_exit(session_id, Some(0))?;
    runtime.pump_events_at(2_000)?;
    let resized_after_exit = TerminalSize::new(140, 44, 8, 16)?;
    runtime.resize_viewport(resized_after_exit)?;
    assert_eq!(
        runtime.session_backend().recorded_size(session_id),
        Some(resized)
    );
    Ok(())
}

#[test]
fn runtime_isolates_focus_write_failures_and_tracks_window_blur_unread_count()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let claude = runtime.spawn_local_session("claude".into(), None)?;
    let codex = runtime.spawn_local_session("codex".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(codex));

    // Claude sends OSC 7501 startup probe + enables DECSET 1004 while in background.
    runtime
        .session_backend_mut()
        .push_output(claude, b"\x1b]7501;?\x1b\\\x1b[?1004h".to_vec())?;
    // Codex enables DECSET 1004 while active.
    runtime
        .session_backend_mut()
        .push_output(codex, b"\x1b[?1004h".to_vec())?;
    runtime.pump_events_at(1_000)?;

    let expected_claude_input = [OSC_7501_CAPABILITY_RESPONSE, FOCUS_OUT_SEQUENCE].concat();
    assert_eq!(
        runtime.session_backend().written_input(claude),
        Some(expected_claude_input.as_slice())
    );
    assert_eq!(
        runtime.session_backend().written_input(codex),
        Some(FOCUS_IN_SEQUENCE)
    );

    // Window blurs -> active Codex receives Focus Out (\x1b[O]), and BOTH attention sessions count as unread.
    runtime.set_window_focused(false)?;
    let expected_codex_blurred = [FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE].concat();
    assert_eq!(
        runtime.session_backend().written_input(codex),
        Some(expected_codex_blurred.as_slice())
    );

    runtime.session_backend_mut().push_output(
        claude,
        b"\x1b]7501;state=blocked:kind=permission\x07".to_vec(),
    )?;
    runtime
        .session_backend_mut()
        .push_output(codex, b"\x1b]9;Approval requested\x07".to_vec())?;
    runtime.pump_events_at(2_000)?;

    assert_eq!(
        runtime
            .controller()
            .session(claude)
            .map(|session| session.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(
        runtime
            .controller()
            .session(codex)
            .map(|session| session.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(runtime.controller().unread_attention_count(), 2);

    // Window regains focus -> active Codex clears its unread flag; Claude remains unread.
    runtime.set_window_focused(true)?;
    assert_eq!(runtime.controller().unread_attention_count(), 1);

    // Cmd+Shift+U jumps to Claude; unresolved Codex moves to background and becomes unread.
    assert_eq!(runtime.focus_next_attention_session(), Some(claude));
    assert_eq!(runtime.controller().active_session_id(), Some(claude));
    assert_eq!(runtime.controller().unread_attention_count(), 1);
    assert!(
        runtime
            .session_backend()
            .written_input(claude)
            .is_some_and(|bytes| bytes.ends_with(FOCUS_IN_SEQUENCE))
    );
    assert!(
        runtime
            .session_backend()
            .written_input(codex)
            .is_some_and(|bytes| bytes.ends_with(FOCUS_OUT_SEQUENCE))
    );

    // Pressing Enter in Claude clears NeedsAttention back to Running.
    runtime.send_key_to_active(&TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    })?;
    assert_eq!(
        runtime
            .controller()
            .session(claude)
            .map(|session| session.status),
        Some(SessionStatus::Running)
    );

    // Injecting a focus-write failure on `claude` must NOT break spawning a new Session,
    // and the deferred error surfaces cleanly on the next pump_events_at.
    runtime
        .session_backend_mut()
        .fail_next_write(claude, "broken pipe");
    let third = runtime.spawn_local_session("agy".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(third));
    assert_eq!(
        runtime.pump_events_at(3_000),
        Err(CoreError::backend("sim write", "broken pipe"))
    );

    // Next Cmd+Shift+U jumps straight to Codex.
    assert_eq!(runtime.focus_next_attention_session(), Some(codex));
    assert_eq!(runtime.controller().active_session_id(), Some(codex));
    Ok(())
}

#[test]
fn osc_signal_scanner_matches_byte_by_byte_across_chunk_boundaries_and_caps() {
    let mut stream = Vec::new();
    stream.extend(std::iter::repeat_n(b'A', 137));
    stream.extend_from_slice("UTF-8 漢字 🚀 ".as_bytes());
    stream.push(0x07);
    stream.extend_from_slice(b"\x1b[38;2;122;184;255mcolored\x1b[0m");
    stream.extend(std::iter::repeat_n(b'B', 95));
    stream.extend_from_slice(b"\x1b]133;A\x07\x1b]9;tab\tinside\x07");
    stream.extend_from_slice(b"\x1b]9;aborted_by_can\x18still_ground\x07");
    stream.extend_from_slice(b"\x1b]9;aborted_by_sub\x1a\x1b]133;C\x1b\\");
    stream.extend_from_slice(b"\x1b]9;aborted_by_nl\n\x1b]9;after_nl\x07");

    let mut exact_cap = b"\x1b]9;".to_vec();
    exact_cap.extend(std::iter::repeat_n(b'x', 8_192 - 2));
    exact_cap.push(0x07);
    stream.extend_from_slice(&exact_cap);

    let mut over_cap = b"\x1b]9;".to_vec();
    over_cap.extend(std::iter::repeat_n(b'y', 8_192 - 1));
    over_cap.push(0x07);
    stream.extend_from_slice(&over_cap);

    let mut long_ignored_osc = b"\x1b]9;".to_vec();
    long_ignored_osc.extend(std::iter::repeat_n(b'm', 8_192 + 256));
    long_ignored_osc.push(0x07);
    stream.extend_from_slice(&long_ignored_osc);

    let mut exact_dcs = b"\x1bPtmux;\x1b\x1b]9;".to_vec();
    exact_dcs.extend(std::iter::repeat_n(b'z', 8_192 - 11));
    exact_dcs.extend_from_slice(b"\x07\x1b\\");
    stream.extend_from_slice(&exact_dcs);

    let mut over_dcs = b"\x1bPtmux;\x1b\x1b]9;".to_vec();
    over_dcs.extend(std::iter::repeat_n(b'w', 8_192 - 10));
    over_dcs.extend_from_slice(b"\x07\x1b\\");
    stream.extend_from_slice(&over_dcs);

    let mut long_ignored_dcs = b"\x1bPtmux;".to_vec();
    long_ignored_dcs.extend(std::iter::repeat_n(b'q', 8_192 + 256));
    long_ignored_dcs.extend_from_slice(b"\x18\x07");
    stream.extend_from_slice(&long_ignored_dcs);

    stream.extend_from_slice(b"\x1bPshort_dcs_with_can\x18\x07");
    stream.extend_from_slice(
        b"\x1bPtmux;\x1b\x1b]7501;state=done:msg=YWxsIGdvb2Q=\x1b\x1b\\\x1b\\\x1b]133;D;0\x07",
    );

    let mut reference_scanner = OscSignalScanner::new();
    let mut expected = Vec::new();
    for &byte in &stream {
        reference_scanner.feed(&[byte], &mut expected);
    }

    assert!(expected.iter().any(|ev| matches!(
        ev,
        TerminalEvent::DesktopNotification { body, .. } if body.len() == 8_190
    )));
    assert!(!expected.iter().any(|ev| matches!(
        ev,
        TerminalEvent::DesktopNotification { body, .. } if body.starts_with('y')
    )));
    assert!(expected.iter().any(|ev| matches!(
        ev,
        TerminalEvent::DesktopNotification { body, .. } if body.starts_with('z')
    )));
    assert!(!expected.iter().any(|ev| matches!(
        ev,
        TerminalEvent::DesktopNotification { body, .. } if body.starts_with('w')
    )));

    for chunk_size in [
        1,
        2,
        3,
        7,
        15,
        16,
        17,
        31,
        32,
        63,
        64,
        65,
        128,
        4_096,
        stream.len(),
    ] {
        let mut scanner = OscSignalScanner::new();
        let mut actual = Vec::new();
        for chunk in stream.chunks(chunk_size) {
            scanner.feed(chunk, &mut actual);
        }
        assert_eq!(
            actual, expected,
            "OscSignalScanner diverged at chunk_size={chunk_size}"
        );
    }
}
