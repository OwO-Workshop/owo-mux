#![cfg(feature = "sim")]

use code_buddy_core::{
    CockpitRuntime, CoreError, FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE, Host, HostId, KeyModifiers,
    OSC_7501_CAPABILITY_RESPONSE, POST_ENTER_GRACE_MS, ProgramStatusEvent, ProgramStatusState,
    SILENCE_DEBOUNCE_MS, SessionProcessLiveness, SessionStateDetector, SessionStatus,
    ShellIntegrationEvent, SimSessionBackend, SimTerminalBackend, TerminalBackend, TerminalEvent,
    TerminalKeyInput, TerminalProgressState, TerminalSize,
};

fn build_sim_runtime() -> Result<CockpitRuntime<SimSessionBackend, SimTerminalBackend>, CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    Ok(CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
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

    // BEL-terminated query also receives the capability response.
    terminal.feed_bytes(b"\x1b]7501;?\x07")?;
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec()
        )]
    );

    // Structured OSC 7501 state updates including base64 message and progress.
    terminal.feed_bytes(
        b"\x1b]7501;state=working:progress=42\x1b\\\x1b]7501;state=blocked:kind=permission:msg=QWxsb3cgY2FyZ28gdGVzdD8=\x07",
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
        ]
    );
    Ok(())
}

#[test]
fn terminal_unwraps_tmux_dcs_passthrough_and_survives_oversized_osc() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    // Oversized unterminated OSC must be discarded safely without breaking later sequences.
    let mut oversized = b"\x1b]7501;state=".to_vec();
    oversized.extend(std::iter::repeat_n(b'a', 12_000));
    oversized.push(0x07);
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
fn terminal_parses_osc_9_9_4_777_133_and_decset_1004_modes() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    assert!(!terminal.focus_reporting_enabled()?);
    terminal.feed_bytes(b"\x1b[?1004h")?;
    assert!(terminal.focus_reporting_enabled()?);
    terminal.feed_bytes(b"\x1b[?1004l")?;
    assert!(!terminal.focus_reporting_enabled()?);

    // OSC 9;9;<pwd> is a CWD update, NOT a desktop notification.
    terminal.feed_bytes(
        b"\x1b]9;9;/Users/dev\x07\x1b]9;Codex finished\x07\x1b]9;4;4;60\x07\x1b]777;notify;Codex;Approval needed\x1b\\\x1b]133;C\x07\x1b]133;D;2\x1b\\",
    )?;
    assert_eq!(
        terminal.drain_events(),
        vec![
            TerminalEvent::DesktopNotification {
                title: String::new(),
                body: "Codex finished".into(),
            },
            TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(60),
            },
            TerminalEvent::DesktopNotification {
                title: "Codex".into(),
                body: "Approval needed".into(),
            },
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(2),
            }),
        ]
    );
    Ok(())
}

#[test]
fn detector_maps_osc_7501_lifecycle_and_unfocused_unread_completion() {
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

    // Blocked switches to NeedsAttention with detail.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: Some("permission".into()),
                progress: None,
                message: Some("Run rm?".into()),
            }),
            101_000,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(detector.attention_detail(), Some("permission: Run rm?"));

    // Unfocused done becomes NeedsAttention (unread completion) until focused -> Stopped.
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
                state: ProgramStatusState::Done,
                kind: None,
                progress: None,
                message: None,
            }),
            103_000,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(detector.on_focus_changed(true), SessionStatus::Stopped);

    // Focused done goes directly to Stopped; error goes to Error.
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
            104_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Done,
                kind: None,
                progress: None,
                message: None,
            }),
            105_000,
        ),
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Error,
                kind: None,
                progress: None,
                message: Some("API timeout".into()),
            }),
            106_000,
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
            107_000,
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

    // OSC 9;4 progress states map cleanly.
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
                state: TerminalProgressState::Set,
                progress: Some(80),
            },
            2_300,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Remove,
                progress: None,
            },
            2_400,
        ),
        SessionStatus::Stopped
    );

    // OSC 133 C -> Running, D;0 -> Stopped (focused) / NeedsAttention (background), D;1 -> Error.
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            3_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        focused.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(1),
            }),
            3_100,
        ),
        SessionStatus::Error
    );
    assert_eq!(
        background.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            3_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        background.on_terminal_event(
            &TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(0),
            }),
            3_100,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(background.on_focus_changed(true), SessionStatus::Stopped);
}

#[test]
fn detector_silence_debounce_post_enter_grace_and_liveness_boundaries() {
    let mut detector = SessionStateDetector::new(true);

    // Layer 2: foreground agent starts running.
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
                has_active_child_process: false,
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

    // Active child subprocess (e.g. silent cargo build) suppresses silence debounce.
    assert_eq!(
        detector.on_user_input(b"\r", 40_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
                has_active_child_process: true,
            },
            41_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(detector.on_tick(100_000), SessionStatus::Running);

    // Foreground job exiting back to login shell transitions to Stopped.
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: false,
                has_active_child_process: false,
            },
            101_000,
        ),
        SessionStatus::Stopped
    );
}

#[test]
fn runtime_end_to_end_osc_7501_decset_1004_and_attention_cycling() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let claude = runtime.spawn_local_session("claude".into(), None)?;
    let codex = runtime.spawn_local_session("codex".into(), None)?;
    // Active session is `codex`; `claude` is in the background.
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

    // Window blurs -> active Codex receives Focus Out (\x1b[O]), so Codex's OSC 9 flags attention.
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
        runtime.controller().session(claude).map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(
        runtime.controller().session(codex).map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(runtime.controller().unread_attention_count(), 1);

    // Window regains focus, then Cmd+Shift+U cycles cleanly across attention sessions
    // and emits DECSET 1004 Focus Out / Focus In on switch.
    runtime.set_window_focused(true)?;
    assert_eq!(runtime.focus_next_attention_session(), Some(claude));
    assert_eq!(runtime.controller().active_session_id(), Some(claude));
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
        runtime.controller().session(claude).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    // Next Cmd+Shift+U jumps straight to Codex.
    assert_eq!(runtime.focus_next_attention_session(), Some(codex));
    assert_eq!(runtime.controller().active_session_id(), Some(codex));
    Ok(())
}
