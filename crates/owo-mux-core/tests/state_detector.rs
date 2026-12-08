#![cfg(feature = "sim")]

use owo_mux_core::{
    CockpitRuntime, CoreError, FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE, FOCUS_REDRAW_SUPPRESSION_MS,
    Host, HostId, IDLE_PROMPT_ENTER_GRACE_MS, IDLE_PROMPT_SETTLE_MS, KeyModifiers,
    OSC_7501_CAPABILITY_RESPONSE, OscSignalScanner, POST_ENTER_GRACE_MS, ProgramStatusEvent,
    ProgramStatusState, SILENCE_DEBOUNCE_MS, SessionProcessLiveness, SessionStateDetector,
    SessionStatus, ShellIntegrationEvent, SimSessionBackend, SimTerminalBackend, TerminalBackend,
    TerminalEvent, TerminalKeyInput, TerminalProgressState, TerminalSize, ViewportActivity,
};

fn build_sim_runtime() -> Result<CockpitRuntime<SimSessionBackend, SimTerminalBackend>, CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("local"), "Local");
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

    for byte in b"\x1b]7501;?\x1b\\" {
        terminal.feed_bytes(&[*byte])?;
    }
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec()
        )]
    );

    terminal.feed_bytes(b"\x1b]7501;?")?;
    terminal.feed_bytes(b"\x07")?;
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::PtyWrite(
            OSC_7501_CAPABILITY_RESPONSE.to_vec()
        )]
    );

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

    terminal.feed_bytes(
        b"\x1b]9;9;/home/user\x07\x1b]133;C\x07\x1b]9;Codex finished\x07\x07\x1b]9;4;4;60\x07\x1b]777;notify;Codex;Approval needed\x1b\\\x1b]133;D;2\x1b\\",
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

    assert_eq!(
        detector.on_terminal_event(&TerminalEvent::Bell, 100_500),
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
            101_000,
        ),
        SessionStatus::Stopped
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
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_terminal_event(&TerminalEvent::Bell, 101_200),
        SessionStatus::Stopped
    );
    assert_eq!(detector.on_focus_changed(true), SessionStatus::Stopped);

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
        SessionStatus::Stopped
    );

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
        SessionStatus::Stopped
    );
    assert_eq!(background.on_focus_changed(true), SessionStatus::Stopped);
}

#[test]
fn detector_silence_debounce_recovery_post_enter_grace_and_idle_shell_guards() {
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

    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );

    let resumed_at = 1_000 + SILENCE_DEBOUNCE_MS + 1_500;
    assert_eq!(
        detector.on_output_bytes(64, resumed_at),
        SessionStatus::Running
    );

    let enter_at = resumed_at + 4_000;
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
        SessionStatus::Stopped
    );

    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: false,
            },
            enter_at + POST_ENTER_GRACE_MS + 10_000,
        ),
        SessionStatus::Stopped
    );
}

#[test]
fn runtime_preserves_stopped_on_same_chunk_prompt_and_resizes_live_stopped_sessions()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]133;C\x07compiling...\r\n\x1b]133;D;0\x07\x1b]133;A\x07dev@local ~/code % \x1b]133;B\x07".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.status),
        Some(SessionStatus::Stopped)
    );

    let resized = TerminalSize::new(120, 40, 8, 16)?;
    runtime.resize_viewport(resized)?;
    assert_eq!(
        runtime.session_backend().recorded_size(session_id),
        Some(resized)
    );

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

    runtime
        .session_backend_mut()
        .push_output(claude, b"\x1b]7501;?\x1b\\\x1b[?1004h".to_vec())?;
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

    runtime.set_window_focused(true)?;
    assert_eq!(runtime.controller().unread_attention_count(), 1);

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

    runtime
        .session_backend_mut()
        .fail_next_write(claude, "broken pipe");
    let third = runtime.spawn_local_session("agy".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(third));
    assert_eq!(
        runtime.pump_events_at(3_000),
        Err(CoreError::backend("sim write", "broken pipe"))
    );

    assert_eq!(runtime.focus_next_attention_session(), Some(codex));
    assert_eq!(runtime.controller().active_session_id(), Some(codex));
    Ok(())
}

#[test]
fn detector_next_tick_deadline_ms_tracks_silence_and_post_enter_grace_exact_boundaries() {
    let mut detector = SessionStateDetector::new(true);
    assert_eq!(detector.next_tick_deadline_ms(), None);
    assert!(!detector.is_tick_due(10_000));

    detector.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    assert_eq!(
        detector.next_tick_deadline_ms(),
        Some(1_000 + SILENCE_DEBOUNCE_MS)
    );
    assert!(!detector.is_tick_due(1_000 + SILENCE_DEBOUNCE_MS - 1));
    assert!(detector.is_tick_due(1_000 + SILENCE_DEBOUNCE_MS));

    detector.on_user_input(b"\r", 2_000);
    assert_eq!(
        detector.next_tick_deadline_ms(),
        Some(2_000 + POST_ENTER_GRACE_MS)
    );
    assert!(!detector.is_tick_due(2_000 + POST_ENTER_GRACE_MS - 1));
    assert!(detector.is_tick_due(2_000 + POST_ENTER_GRACE_MS));

    detector.on_process_exit(Some(0));
    assert_eq!(detector.next_tick_deadline_ms(), None);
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

#[test]
fn detector_keeps_silent_build_running_past_30s_and_recovers_from_small_output() {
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

    assert_eq!(detector.on_tick(1_000 + 3_500), SessionStatus::Running);
    assert_eq!(detector.on_tick(1_000 + 15_000), SessionStatus::Running);
    assert_eq!(detector.on_tick(1_000 + 30_000), SessionStatus::Running);
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );

    assert_eq!(
        detector.on_output_bytes(3, 1_000 + SILENCE_DEBOUNCE_MS + 500),
        SessionStatus::Running
    );

    let mut background = SessionStateDetector::new(false);
    assert_eq!(
        background.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
            },
            1_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        background.on_terminal_event(&TerminalEvent::Bell, 2_000),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        background.on_output_bytes(3, 2_500),
        SessionStatus::NeedsAttention
    );
}

#[test]
fn detector_active_subagents_via_osc_7501_keeps_session_running_until_zero() {
    let mut detector = SessionStateDetector::new(false);
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
            },
            1_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::SessionTelemetry(owo_mux_core::SessionTelemetry {
                context_used_percent: Some(32),
                active_subagents: Some(2),
                ..owo_mux_core::SessionTelemetry::default()
            }),
            1_500,
        ),
        SessionStatus::Running
    );
    assert_eq!(detector.next_tick_deadline_ms(), None);
    assert_eq!(
        detector.on_tick(1_500 + SILENCE_DEBOUNCE_MS + 60_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(&TerminalEvent::Bell, 2_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::DesktopNotification {
                title: "Agent".into(),
                body: "Subagent finished".into(),
            },
            2_500,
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
            3_000,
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
            3_500,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::SessionTelemetry(owo_mux_core::SessionTelemetry {
                context_used_percent: Some(35),
                active_subagents: Some(0),
                ..owo_mux_core::SessionTelemetry::default()
            }),
            4_000,
        ),
        SessionStatus::Stopped
    );

    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::SessionTelemetry(owo_mux_core::SessionTelemetry {
                context_used_percent: None,
                active_subagents: Some(1),
                ..owo_mux_core::SessionTelemetry::default()
            }),
            4_500,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: Some("permission".into()),
                progress: None,
                message: Some("Allow command?".into()),
            }),
            5_000,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::SessionTelemetry(owo_mux_core::SessionTelemetry {
                context_used_percent: Some(36),
                active_subagents: Some(1),
                ..owo_mux_core::SessionTelemetry::default()
            }),
            5_500,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Error,
                kind: None,
                progress: None,
                message: Some("API failure".into()),
            }),
            6_000,
        ),
        SessionStatus::Error
    );
    assert_eq!(detector.on_process_exit(Some(0)), SessionStatus::Stopped);

    let mut progress_detector = SessionStateDetector::new(false);
    assert_eq!(
        progress_detector.on_active_subagents_changed(2, 1_000),
        SessionStatus::Running
    );
    assert_eq!(
        progress_detector.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(50),
            },
            1_500,
        ),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        progress_detector.on_terminal_event(
            &TerminalEvent::ProgressReport {
                state: TerminalProgressState::Remove,
                progress: None,
            },
            2_000,
        ),
        SessionStatus::Running
    );
}

#[test]
fn detector_viewport_active_work_indicators_suppress_silence_and_allow_permission_prompts() {
    let active_cases: [&[&str]; 10] = [
        &["⠋ Thinking… (esc to interrupt · 12s)"],
        &["• Working (12s • esc to interrupt)"],
        &["Working... (esc to cancel)"],
        &["esc to cancel"],
        &["✶ Crunching… (ctrl+c to interrupt)"],
        &["agy │ ⠸ Building workspace"],
        &["Thinking…"],
        &["Working..."],
        &["✽ Deliberating… (3s · thinking)"],
        &[
            "Allow Bash(cargo test)? (y/n)",
            "y",
            "⠋ Thinking… (esc to interrupt · 8s)",
            "opus 4.6 │ ctx 27% │ main",
        ],
    ];
    for lines in active_cases {
        let owned: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
        assert!(
            SessionStateDetector::has_active_work_indicator(&owned),
            "expected active work indicator for {owned:?}"
        );
    }

    let idle_or_prompt_cases: [&[&str]; 12] = [
        &["❯ ", "opus 4.6 │ ctx 27% │ main"],
        &[
            "Do you want to proceed?",
            "❯ 1. Yes",
            "  2. No",
            "Enter to confirm · Esc to cancel",
        ],
        &[
            "Do you want to make this edit to src/main.rs?",
            "❯ 1. Yes",
            "  2. No",
            "Esc to cancel · Tab to amend",
        ],
        &[
            "Do you want to proceed?",
            "❯ 1. Yes",
            "  2. No",
            "Esc to cancel",
        ],
        &["↑↓ to navigate · Esc to cancel"],
        &["Allow Bash(cargo test)? (y/n)"],
        &["Working...", "Allow Bash(rm -rf /tmp/foo)? (y/n)"],
        &["opus 4.6 │ thinking │ ctx 27%"],
        &["✓ Working (all tests pass)"],
        &["Working... done"],
        &["I was thinking about this fix and it is working now."],
        &["braille spinner glyphs: ⠋⠙⠹"],
    ];
    for lines in idle_or_prompt_cases {
        let owned: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
        assert!(
            !SessionStateDetector::has_active_work_indicator(&owned),
            "unexpected active work indicator for {owned:?}"
        );
    }

    let mut detector = SessionStateDetector::new(false);
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
            },
            1_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );

    let active_at = 1_000 + SILENCE_DEBOUNCE_MS + 500;
    assert_eq!(
        detector.on_viewport_active_work_changed(true, active_at),
        SessionStatus::Running
    );
    assert_eq!(detector.next_tick_deadline_ms(), None);
    assert_eq!(
        detector.on_tick(active_at + SILENCE_DEBOUNCE_MS + 60_000),
        SessionStatus::Running
    );

    let cleared_at = active_at + SILENCE_DEBOUNCE_MS + 61_000;
    assert_eq!(
        detector.on_viewport_active_work_changed(false, cleared_at),
        SessionStatus::Running
    );
    assert_eq!(
        detector.next_tick_deadline_ms(),
        Some(cleared_at + SILENCE_DEBOUNCE_MS)
    );
    assert_eq!(
        detector.on_tick(cleared_at + SILENCE_DEBOUNCE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(cleared_at + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );
}

#[test]
fn detector_classifies_viewport_3_way_promotes_interactive_prompts_and_settles_idle_prompts() {
    let to_lines = |slice: &[&str]| -> Vec<String> { slice.iter().map(|s| (*s).into()).collect() };

    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "Should I run tests?",
            "────────────────────────────────────────",
            "● Agent(self: Ticket #42 Worker) · Model X  Reading file · 4m52s",
            "────────────────────────────────────────",
            ">",
            "agy · ctx 35% · main",
        ])),
        ViewportActivity::ActiveWork
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "● Running command · 12s",
            "ctrl+c to stop",
        ])),
        ViewportActivity::ActiveWork
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "Run command: cargo test --workspace",
            "> 1. Yes, run command",
            "  2. Always allow",
            "↑/↓ Navigate · tab Amend",
        ])),
        ViewportActivity::InteractivePrompt
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "I found two config files in this repository.",
            "Which one should I edit?",
            "────────────────────────────────────────",
            ">",
            "────────────────────────────────────────",
            "agy · ctx 22% · ? for shortcuts",
        ])),
        ViewportActivity::InteractivePrompt
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "All unit tests pass and the diff is clean.",
            "────────────────────────────────────────",
            ">",
            "────────────────────────────────────────",
            "agy · ctx 22% · ? for shortcuts",
        ])),
        ViewportActivity::IdlePrompt
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "PR #42 is ready for you to approve and merge.",
            "────────────────────────────────────────",
            "›",
        ])),
        ViewportActivity::IdlePrompt
    );

    let mut focused_prompt = SessionStateDetector::new(true);
    focused_prompt.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    assert_eq!(
        focused_prompt.on_viewport_activity_changed(ViewportActivity::InteractivePrompt, 1_500),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        focused_prompt.on_focus_changed_at(true, 1_600),
        SessionStatus::NeedsAttention
    );
    assert_eq!(
        focused_prompt.on_user_input(b"\r", 2_000),
        SessionStatus::Running
    );

    let mut focused_idle = SessionStateDetector::new(true);
    focused_idle.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    focused_idle.on_output_bytes(120, 1_100);
    assert_eq!(
        focused_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 1_500),
        SessionStatus::Running
    );
    assert_eq!(
        focused_idle.on_tick(1_500 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );
    assert_eq!(focused_idle.next_tick_deadline_ms(), None);

    let mut unfocused_idle = SessionStateDetector::new(false);
    unfocused_idle.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    unfocused_idle.on_viewport_activity_changed(ViewportActivity::ActiveWork, 1_100);
    unfocused_idle.on_output_bytes(120, 1_200);
    unfocused_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 1_500);
    assert_eq!(
        unfocused_idle.on_tick(1_500 + IDLE_PROMPT_SETTLE_MS),
        SessionStatus::Stopped
    );
    assert_eq!(
        unfocused_idle.on_focus_changed_at(true, 1_500 + IDLE_PROMPT_SETTLE_MS + 100),
        SessionStatus::Stopped
    );
    assert_eq!(
        unfocused_idle.on_tick(1_500 + SILENCE_DEBOUNCE_MS * 3),
        SessionStatus::Stopped
    );
}

#[test]
fn detector_focus_clears_silence_attention_and_suppresses_focus_redraw_bursts() {
    let mut detector = SessionStateDetector::new(false);
    detector.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    detector.on_output_bytes(64, 1_000);
    assert_eq!(
        detector.on_tick(1_000 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );
    let focused_at = 1_000 + SILENCE_DEBOUNCE_MS + 500;
    assert_eq!(
        detector.on_focus_changed_at(true, focused_at),
        SessionStatus::Stopped
    );

    let blurred_at = focused_at + 2_000;
    assert_eq!(
        detector.on_focus_changed_at(false, blurred_at),
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_output_bytes(400, blurred_at + 200),
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_output_bytes(400, blurred_at + FOCUS_REDRAW_SUPPRESSION_MS - 1),
        SessionStatus::Stopped
    );
    assert_eq!(detector.next_tick_deadline_ms(), None);
    assert_eq!(
        detector.on_tick(blurred_at + 60_000),
        SessionStatus::Stopped
    );

    detector.on_terminal_redraw(blurred_at + 70_000);
    assert_eq!(
        detector.on_output_bytes(512, blurred_at + 70_000 + FOCUS_REDRAW_SUPPRESSION_MS - 1),
        SessionStatus::Stopped
    );
    assert_eq!(
        detector.on_output_bytes(64, blurred_at + 70_000 + FOCUS_REDRAW_SUPPRESSION_MS),
        SessionStatus::Running
    );

    let mut prompt_wakeup = SessionStateDetector::new(true);
    prompt_wakeup.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    prompt_wakeup.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 1_100);
    assert_eq!(
        prompt_wakeup.on_tick(1_100 + SILENCE_DEBOUNCE_MS),
        SessionStatus::Stopped
    );
    let switch_at = 1_100 + SILENCE_DEBOUNCE_MS + 500;
    assert_eq!(
        prompt_wakeup.on_focus_changed_at(false, switch_at),
        SessionStatus::Stopped
    );
    assert_eq!(
        prompt_wakeup.on_viewport_activity_changed(ViewportActivity::ActiveWork, switch_at + 100),
        SessionStatus::Running
    );
}

#[test]
fn detector_classifies_visible_error_banners_above_bare_prompt_without_prose_false_positives() {
    let to_lines = |slice: &[&str]| -> Vec<String> { slice.iter().map(|s| (*s).into()).collect() };

    let error_cases: [&[&str]; 9] = [
        &[
            "⚠ Statusline Error",
            "⎿  ⚠ Statusline error: command failed: exit status 127",
            "   Full logs at: /var/log/agent/statusline.log",
            "────────────────────────────────────────",
            ">",
            "────────────────────────────────────────",
            "agy · ctx 22% · ? for shortcuts",
        ],
        &[
            "⚠ Individual quota reached. Your quota will reset in 3h 15m.",
            "Error ID: req-987654",
            "────────────────────────────────────────",
            ">",
            "────────────────────────────────────────",
            "agy · ctx 30% · main",
        ],
        &[
            "⚠ Individual quota reached. Your quota will reset",
            "at 14:30 UTC.",
            "────────────────────────────────────────",
            "›",
        ],
        &[
            "✕ Error: API request failed with HTTP 529",
            "────────────────────────────────────────",
            "❯",
        ],
        &[
            "✗ Error: Connection refused",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ API Error",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "Fatal error: worker runtime crashed",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⎿  command failed: exit status 127: missing-helper",
            "   Full logs at: /var/log/agent/helper.log",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "╭──────────────────────────────────────╮",
            "│ ⚠ API Error: upstream timeout        │",
            "╰──────────────────────────────────────╯",
            ">",
        ],
    ];
    for lines in error_cases {
        let owned = to_lines(lines);
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&owned),
            ViewportActivity::ErrorPrompt,
            "expected ErrorPrompt for {owned:?}"
        );
    }

    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "⚠ Statusline Error",
            "● Agent(self: Worker) · Model X  Running command · 12s",
            "────────────────────────────────────────",
            ">",
        ])),
        ViewportActivity::ActiveWork
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "⚠ Statusline Error",
            "Allow Bash(cargo test)? (y/n)",
            "Enter to confirm · Esc to cancel",
        ])),
        ViewportActivity::InteractivePrompt
    );
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&to_lines(&[
            "⚠ Statusline Error",
            "",
            "Should I retry with a fallback command?",
            "────────────────────────────────────────",
            ">",
        ])),
        ViewportActivity::InteractivePrompt
    );

    let idle_prose_cases: [&[&str]; 10] = [
        &[
            "Fixed the error handling in parser.rs.",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "0 errors, 0 warnings across the workspace.",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "Updated Error ID formatting and API error retries.",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ Warning: 3 unused imports in lib.rs",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ 0 errors found",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "✗ error-prone helper replaced",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ API Error: 529 Overloaded",
            "",
            "All unit tests now pass.",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ API Error: 529 Overloaded",
            "────────────────────────────────────────",
            "All unit tests now pass.",
            "────────────────────────────────────────",
            ">",
        ],
        &[
            "⚠ Statusline Error",
            "● All unit tests now pass.",
            "────────────────────────────────────────",
            ">",
        ],
        &["Fatal error: build failed", "dev@host ~/repo %"],
    ];
    for lines in idle_prose_cases {
        let owned = to_lines(lines);
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&owned),
            ViewportActivity::IdlePrompt,
            "expected IdlePrompt (not ErrorPrompt) for {owned:?}"
        );
    }
}

#[test]
fn detector_settles_calm_idle_prompt_in_2s_with_repaint_immunity_and_no_false_attach_alert() {
    let mut attached_idle = SessionStateDetector::new(false);
    attached_idle.on_output_bytes(480, 1_000);
    attached_idle.on_process_liveness(
        SessionProcessLiveness {
            foreground_job_active: true,
        },
        1_000,
    );
    assert_eq!(
        attached_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 1_000),
        SessionStatus::Running
    );
    assert_eq!(
        attached_idle.next_tick_deadline_ms(),
        Some(1_000 + IDLE_PROMPT_SETTLE_MS)
    );

    assert_eq!(
        attached_idle.on_output_bytes(220, 2_000),
        SessionStatus::Running
    );
    assert_eq!(
        attached_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 2_500),
        SessionStatus::Running
    );
    assert_eq!(
        attached_idle.next_tick_deadline_ms(),
        Some(1_000 + IDLE_PROMPT_SETTLE_MS)
    );
    assert_eq!(
        attached_idle.on_tick(1_000 + IDLE_PROMPT_SETTLE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        attached_idle.on_tick(1_000 + IDLE_PROMPT_SETTLE_MS),
        SessionStatus::Stopped
    );
    assert_eq!(attached_idle.next_tick_deadline_ms(), None);

    assert_eq!(
        attached_idle.on_output_bytes(240, 14_000),
        SessionStatus::Stopped
    );
    assert_eq!(
        attached_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 14_500),
        SessionStatus::Stopped
    );
    assert_eq!(attached_idle.next_tick_deadline_ms(), None);

    let mut zero_bytes_idle = SessionStateDetector::new(false);
    assert_eq!(
        zero_bytes_idle.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 5_000),
        SessionStatus::Running
    );
    assert_eq!(
        zero_bytes_idle.next_tick_deadline_ms(),
        Some(5_000 + IDLE_PROMPT_SETTLE_MS)
    );
    assert_eq!(
        zero_bytes_idle.on_tick(5_000 + IDLE_PROMPT_SETTLE_MS),
        SessionStatus::Stopped
    );

    let mut focused_turn = SessionStateDetector::new(true);
    focused_turn.on_viewport_activity_changed(ViewportActivity::ActiveWork, 1_000);
    focused_turn.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 2_000);
    assert_eq!(
        focused_turn.next_tick_deadline_ms(),
        Some(2_000 + IDLE_PROMPT_SETTLE_MS)
    );
    assert_eq!(
        focused_turn.on_tick(2_000 + IDLE_PROMPT_SETTLE_MS),
        SessionStatus::Stopped
    );

    let mut enter_grace = SessionStateDetector::new(true);
    enter_grace.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 1_000);
    assert_eq!(
        enter_grace.on_tick(1_000 + IDLE_PROMPT_SETTLE_MS),
        SessionStatus::Stopped
    );
    let enter_at = 10_000;
    assert_eq!(
        enter_grace.on_user_input(b"\r", enter_at),
        SessionStatus::Running
    );
    assert_eq!(
        enter_grace.on_viewport_activity_changed(ViewportActivity::IdlePrompt, enter_at + 500),
        SessionStatus::Running
    );
    assert_eq!(
        enter_grace.next_tick_deadline_ms(),
        Some(enter_at + IDLE_PROMPT_ENTER_GRACE_MS)
    );
    assert_eq!(
        enter_grace.on_tick(enter_at + IDLE_PROMPT_SETTLE_MS + 1_000),
        SessionStatus::Running
    );
    assert_eq!(
        enter_grace.on_tick(enter_at + IDLE_PROMPT_ENTER_GRACE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        enter_grace.on_tick(enter_at + IDLE_PROMPT_ENTER_GRACE_MS),
        SessionStatus::Stopped
    );
}

#[test]
fn detector_error_prompt_transitions_survive_redraws_and_clear_on_retry_or_work() {
    let mut detector = SessionStateDetector::new(false);
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 1_000),
        SessionStatus::Error
    );
    assert_eq!(
        detector.on_process_liveness(
            SessionProcessLiveness {
                foreground_job_active: true,
            },
            1_000,
        ),
        SessionStatus::Error
    );
    assert_eq!(detector.on_output_bytes(256, 11_000), SessionStatus::Error);
    assert_eq!(
        detector.on_focus_changed_at(true, 12_000),
        SessionStatus::Error
    );
    assert_eq!(detector.next_tick_deadline_ms(), None);

    assert_eq!(
        detector.on_user_input(b"\r", 15_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 15_500),
        SessionStatus::Running
    );
    assert_eq!(
        detector.next_tick_deadline_ms(),
        Some(15_000 + IDLE_PROMPT_ENTER_GRACE_MS)
    );
    assert_eq!(
        detector.on_tick(15_000 + IDLE_PROMPT_ENTER_GRACE_MS - 1),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_tick(15_000 + IDLE_PROMPT_ENTER_GRACE_MS),
        SessionStatus::Error
    );

    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ActiveWork, 30_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 31_000),
        SessionStatus::Error
    );
    assert_eq!(
        detector.on_active_subagents_changed(1, 32_000),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 32_500),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_active_subagents_changed(0, 33_000),
        SessionStatus::Error
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::IdlePrompt, 34_000),
        SessionStatus::Stopped
    );

    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 35_000),
        SessionStatus::Error
    );
    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
            36_000,
        ),
        SessionStatus::Running
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ErrorPrompt, 36_500),
        SessionStatus::Running
    );

    assert_eq!(
        detector.on_terminal_event(
            &TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Error,
                kind: None,
                progress: None,
                message: Some("fatal".into()),
            }),
            37_000,
        ),
        SessionStatus::Error
    );
    assert_eq!(
        detector.on_viewport_activity_changed(ViewportActivity::ActiveWork, 37_500),
        SessionStatus::Error
    );

    let mut exited_error = SessionStateDetector::new(true);
    assert_eq!(exited_error.on_process_exit(Some(1)), SessionStatus::Error);
    assert_eq!(
        exited_error.on_user_input(b"\r", 1_000),
        SessionStatus::Error
    );
}

/// Fixtures are the bottom 14 rows of real Claude Code 2.1.337 screens (`tmux capture-pane -p`, ANSI stripped, path scrubbed).
#[test]
fn detector_classifies_real_claude_code_screens_with_and_without_harness_statusline() {
    let cases = [
        (
            "idle_placeholder_statusline",
            include_str!("fixtures/claude_code/idle_placeholder_statusline.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_draft_statusline",
            include_str!("fixtures/claude_code/idle_draft_statusline.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_done_statusline",
            include_str!("fixtures/claude_code/idle_done_statusline.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_done_plain",
            include_str!("fixtures/claude_code/idle_done_plain.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_multiline_draft_72",
            include_str!("fixtures/claude_code/idle_multiline_draft_72.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_multiline_draft_120",
            include_str!("fixtures/claude_code/idle_multiline_draft_120.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "idle_wrapped_draft_72",
            include_str!("fixtures/claude_code/idle_wrapped_draft_72.txt"),
            ViewportActivity::IdlePrompt,
        ),
        (
            "working_queued_draft_72",
            include_str!("fixtures/claude_code/working_queued_draft_72.txt"),
            ViewportActivity::ActiveWork,
        ),
        (
            "working_queued_draft_120",
            include_str!("fixtures/claude_code/working_queued_draft_120.txt"),
            ViewportActivity::ActiveWork,
        ),
        (
            "error_api_statusline",
            include_str!("fixtures/claude_code/error_api_statusline.txt"),
            ViewportActivity::ErrorPrompt,
        ),
        (
            "working_thinking_statusline",
            include_str!("fixtures/claude_code/working_thinking_statusline.txt"),
            ViewportActivity::ActiveWork,
        ),
        (
            "working_thinking_plain",
            include_str!("fixtures/claude_code/working_thinking_plain.txt"),
            ViewportActivity::ActiveWork,
        ),
        (
            "working_wide_statusline",
            include_str!("fixtures/claude_code/working_wide_statusline.txt"),
            ViewportActivity::ActiveWork,
        ),
    ];
    for (name, text, expected) in cases {
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&lines),
            expected,
            "fixture {name}"
        );
    }

    let to_lines = |slice: &[&str]| -> Vec<String> { slice.iter().map(|s| (*s).into()).collect() };
    let not_input_box_cases: [&[&str]; 3] = [
        &["---", "> Note: this rewrites history", "---"],
        &["› Explain this codebase", "", "  ⏎ send   ⌃J newline"],
        &["────", "❯ quoted", "  indented", "prose"],
    ];
    let spinner_cases: [(&[&str], ViewportActivity); 2] = [
        (
            &["* Generating… (1m 2s · ↓ 3)", "────", "❯ draft", "────"],
            ViewportActivity::ActiveWork,
        ),
        (
            &["· Loading… (3 files)", "────", "❯ draft", "────"],
            ViewportActivity::IdlePrompt,
        ),
    ];
    for (lines, expected) in spinner_cases {
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&to_lines(lines)),
            expected,
            "{lines:?}"
        );
    }
    for lines in not_input_box_cases {
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&to_lines(lines)),
            ViewportActivity::Unknown,
            "{lines:?}"
        );
    }
}

#[test]
fn runtime_settles_fresh_claude_code_session_at_placeholder_prompt_to_stopped()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("claude".into(), None)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    let screen = include_str!("fixtures/claude_code/idle_placeholder_statusline.txt")
        .lines()
        .collect::<Vec<_>>()
        .join("\r\n");
    runtime
        .session_backend_mut()
        .push_output(session_id, format!("\x1b[2J\x1b[H{screen}").into_bytes())?;
    let _ = runtime.pump_events_at(1_000)?;
    let _ = runtime.pump_events_at(1_000 + IDLE_PROMPT_SETTLE_MS + 500)?;
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Stopped),
        "a fresh Claude Code prompt must settle idle well before the {SILENCE_DEBOUNCE_MS} ms silence debounce"
    );
    Ok(())
}

#[test]
fn claude_spinner_row_recognizes_multi_word_and_hyphenated_status_verbs() {
    let active_rows = [
        "✢ Embellishing… (2s · ↑ 1.2k tokens)",
        "✢ Auto-compacting… (4s · thinking)",
        "✽ Running tests… (12s)",
        "✻ Pre-processing files… (1m 2s)",
        "* Co-authoring patch… (3h 1m)",
    ];
    for row in active_rows {
        let lines = vec![row.to_string(), "────────────────────".to_string(), "❯ ".to_string()];
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&lines),
            ViewportActivity::ActiveWork,
            "expected ActiveWork for Claude spinner row: {row}"
        );
    }
}

#[test]
fn codex_borderless_composer_above_codex_statusline_settles_to_stopped_in_2s()
-> Result<(), CoreError> {
    let to_lines = |slice: &[&str]| -> Vec<String> { slice.iter().map(|s| (*s).into()).collect() };

    // Idle Codex composer with placeholder/draft and Codex statusline below (no horizontal rules).
    for lines in [
        &[
            "Done editing crates/owo-mux-core/src/telemetry.rs.",
            "",
            "› Write tests for @filename",
            "  gpt-5.4 high · 95% left · ~/owo-mux",
        ][..],
        &[
            "› Multi-line draft",
            "  continued here",
            "  ? for shortcuts",
            "  o3 high · 84% left · ~/owo-mux",
        ][..],
        &[
            "› Ask Codex to do anything",
            "gpt-5.3-codex · 100% left · ~/owo-mux",
        ][..],
    ] {
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&to_lines(lines)),
            ViewportActivity::IdlePrompt,
            "expected borderless Codex composer to classify as IdlePrompt: {lines:?}"
        );
    }

    // Old `› prompt` followed by non-indented assistant prose must NOT classify as an idle composer.
    let stale_scrollback = to_lines(&[
        "› Explain this file",
        "Here is an explanation of the file.",
        "gpt-5.4 high · 95% left · ~/owo-mux",
    ]);
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&stale_scrollback),
        ViewportActivity::Unknown
    );

    // End-to-end runtime settle: Codex settles to Stopped in IDLE_PROMPT_SETTLE_MS (2s), not 45s.
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("codex".into(), None)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    let screen = concat!(
        "\x1b[2J\x1b[H",
        "Finished updating telemetry.\r\n",
        "\r\n",
        "› Ask Codex to do anything\r\n",
        "  gpt-5.4 high · 92% left · ~/owo-mux\r\n"
    );
    runtime
        .session_backend_mut()
        .push_output(session_id, screen.as_bytes().to_vec())?;
    let _ = runtime.pump_events_at(1_000)?;
    let _ = runtime.pump_events_at(1_000 + IDLE_PROMPT_SETTLE_MS + 500)?;
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Stopped),
        "idle borderless Codex pane must settle to Stopped within IDLE_PROMPT_SETTLE_MS"
    );
    Ok(())
}

#[test]
fn big_five_viewport_activity_covers_claude_agy_codex_grok_and_kimi() {
    let to_lines = |rows: &[&str]| rows.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

    // Idle prompts across all Big 5 harnesses.
    for (name, lines) in [
        (
            "claude",
            &[
                "────────────────────────────────────────",
                "❯ Try \"refactor state_detector\"",
                "────────────────────────────────────────",
                "Claude Opus 4.6 │ ctx 22%",
            ][..],
        ),
        ("agy", &["❯", "Antigravity │ ctx 18%"][..]),
        (
            "codex",
            &[
                "› Ask Codex to do anything",
                "  gpt-5.4 high · 95% left · ~/owo-mux",
            ][..],
        ),
        ("grok", &[">", "grok-4.3 · 18k / 1.0M · ~/owo-mux"][..]),
        ("kimi-bare", &["✨", "kimi-k2 · context: 14% · ~/owo-mux"][..]),
        (
            "kimi-borderless",
            &[
                "✨ Ask Kimi anything",
                "  kimi-k2 · context: 14% · ~/owo-mux",
            ][..],
        ),
    ] {
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&to_lines(lines)),
            ViewportActivity::IdlePrompt,
            "expected {name} idle viewport to classify as IdlePrompt"
        );
    }

    // Active work cues across Big 5 (including Kimi braille spinner / interrupt hint).
    for (name, lines) in [
        ("claude", &["✢ Thinking… (4s · esc to interrupt)"][..]),
        ("agy", &["● Agent(Explore codebase)"][..]),
        ("codex", &["⠋ Working (3s • esc to interrupt)"][..]),
        ("grok", &["⠹ Thinking... · ctrl+c to cancel"][..]),
        ("kimi", &["⠙ Thinking… · ctrl-c to interrupt"][..]),
    ] {
        assert_eq!(
            SessionStateDetector::classify_viewport_activity(&to_lines(lines)),
            ViewportActivity::ActiveWork,
            "expected {name} active viewport to classify as ActiveWork"
        );
    }

    // Interactive prompt cue for Kimi.
    let kimi_confirm = to_lines(&[
        "Run shell command `cargo test`? [y/n]",
        "✨",
        "kimi-k2 · context: 14% · ~/owo-mux",
    ]);
    assert_eq!(
        SessionStateDetector::classify_viewport_activity(&kimi_confirm),
        ViewportActivity::InteractivePrompt
    );
}
