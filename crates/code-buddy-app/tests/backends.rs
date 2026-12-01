use std::time::{Duration, Instant};

use code_buddy_app::{GhosttyTerminalBackend, LocalPtySessionBackend};
use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, OSC_7501_CAPABILITY_RESPONSE,
    ProgramStatusEvent, ProgramStatusState, SessionBackend, SessionId, SessionOutputEvent,
    SessionProcessLiveness, SessionSpawnConfig, ShellIntegrationEvent, TerminalBackend,
    TerminalEvent, TerminalKeyInput, TerminalProgressState, TerminalRgb, TerminalSize,
};

#[test]
fn ghostty_terminal_backend_renders_ansi_wide_chars_invisible_modes_and_resize()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(30, 6, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(initial_size)?;

    terminal.feed_bytes(
        "\x1b[1;38;2;255;128;64mhi\x1b[0m漢a\x1b[8msecret\x1b[0m\x1b]0;codex\x07\x07\x1b[?2004h\x1b[?1h\x1b[?1004h"
            .as_bytes(),
    )?;

    // SGR 8 concealed text must not leak into visible_text().
    assert_eq!(terminal.visible_text()?, "hi漢a");
    assert!(terminal.bracketed_paste_enabled()?);
    assert!(terminal.application_cursor_keys_enabled()?);
    assert!(terminal.focus_reporting_enabled()?);

    let snapshot = terminal.snapshot()?;
    assert_eq!(snapshot.cols, 30);
    assert_eq!(snapshot.rows, 6);
    assert_eq!(snapshot.cursor.row, 0);

    let row0 = &snapshot.rows_data[0].cells;
    assert_eq!(row0[0].text, "h");
    assert_eq!(row0[0].display_width, 1);
    assert!(row0[0].style.bold);
    assert_eq!(
        row0[0].style.fg,
        Some(TerminalRgb {
            r: 255,
            g: 128,
            b: 64
        })
    );
    // Wide CJK glyph occupies 2 cells: lead cell width 2 + spacer continuation width 0, then 'a' at col 4.
    assert_eq!(row0[2].text, "漢");
    assert_eq!(row0[2].display_width, 2);
    assert_eq!(row0[3].display_width, 0);
    assert_eq!(row0[4].text, "a");
    assert_eq!(row0[4].display_width, 1);
    assert!(row0[5].style.invisible);

    let events = terminal.drain_events();
    assert!(events.contains(&TerminalEvent::TitleChanged("codex".into())));
    assert!(events.contains(&TerminalEvent::Bell));

    let resized = TerminalSize::new(60, 12, 8, 16)?;
    terminal.resize(resized)?;
    assert_eq!(terminal.size(), resized);
    assert_eq!(terminal.snapshot()?.cols, 60);
    assert_eq!(terminal.snapshot()?.rows, 12);
    Ok(())
}

#[test]
fn ghostty_terminal_backend_answers_osc_7501_and_emits_signals_in_stream_order()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 8, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(initial_size)?;

    // Feed OSC 7501 startup query split byte-by-byte across chunks, then remaining signals.
    for byte in b"\x1b]7501;?\x1b\\" {
        terminal.feed_bytes(&[*byte])?;
    }
    terminal.feed_bytes(
        b"\x1b]7501;state=blocked:kind=permission:msg=QWxsb3c=\x07\x1b]133;C\x07\x1b]9;4;4;55\x07\x1b]9;Codex ready\x07\x1b]777;notify;Codex;Check diff\x1b\\\x1b]133;D;0\x1b\\\x1bPtmux;\x1b\x1b]7501;state=working\x07\x1b\\ok",
    )?;

    // None of the status escape sequences may leak visible glyphs into the terminal grid.
    assert_eq!(terminal.visible_text()?, "ok");

    // Signal events must arrive in exact byte-stream order so Layer 1 transitions never invert.
    assert_eq!(
        terminal.drain_events(),
        vec![
            TerminalEvent::PtyWrite(OSC_7501_CAPABILITY_RESPONSE.to_vec()),
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Blocked,
                kind: Some("permission".into()),
                progress: None,
                message: Some("Allow".into()),
            }),
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted),
            TerminalEvent::ProgressReport {
                state: TerminalProgressState::Pause,
                progress: Some(55),
            },
            TerminalEvent::DesktopNotification {
                title: String::new(),
                body: "Codex ready".into(),
            },
            TerminalEvent::DesktopNotification {
                title: "Codex".into(),
                body: "Check diff".into(),
            },
            TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                exit_code: Some(0),
            }),
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
        ]
    );
    Ok(())
}

#[test]
fn local_pty_session_backend_spawns_shell_rejects_duplicate_exchanges_io_and_closes()
-> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let unknown_id = SessionId::new(999);
    assert_eq!(
        backend.write_input(unknown_id, b"hi"),
        Err(CoreError::UnknownSession(unknown_id))
    );

    let session_id = SessionId::new(1);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let spawn_config = SessionSpawnConfig {
        session_id,
        host_id: HostId::new("mbp"),
        program: Some("/bin/sh".into()),
        args: Vec::new(),
        working_directory: Some("/tmp".into()),
        initial_size,
    };
    backend.spawn_session(spawn_config.clone())?;
    assert_eq!(
        backend.spawn_session(spawn_config),
        Err(CoreError::DuplicateSession(session_id))
    );

    let resized = TerminalSize::new(100, 30, 8, 16)?;
    backend.resize_session(session_id, resized)?;
    backend.write_input(session_id, b"printf 'CB_%s_OK\\n' PTY; exit 0\n")?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut captured = Vec::new();
    let mut saw_exit = false;
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            match event {
                SessionOutputEvent::Output {
                    session_id: id,
                    bytes,
                } if id == session_id => {
                    captured.extend_from_slice(&bytes);
                }
                SessionOutputEvent::Exited { session_id: id, .. } if id == session_id => {
                    saw_exit = true;
                }
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&captured);
        if text.contains("CB_PTY_OK") && saw_exit {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let output_text = String::from_utf8_lossy(&captured);
    assert!(
        output_text.contains("CB_PTY_OK"),
        "expected PTY output to contain CB_PTY_OK, got: {output_text:?}"
    );
    assert!(saw_exit, "expected shell session to report exit event");

    backend.close_session(session_id)?;
    Ok(())
}

#[test]
fn local_pty_session_backend_reports_foreground_process_liveness_via_tcgetpgrp()
-> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(42);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;

    // Interactive zsh with `-f` skips user dotfiles while keeping POSIX job control active.
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("mbp"),
        program: Some("/bin/zsh".into()),
        args: vec!["-f".into(), "-i".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
    })?;

    let idle_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_initial_idle = false;
    while Instant::now() < idle_deadline {
        let _ = backend.poll_events();
        if backend.session_liveness(session_id)
            == Some(SessionProcessLiveness {
                foreground_job_active: false,
            })
        {
            saw_initial_idle = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_initial_idle,
        "expected interactive zsh prompt to report foreground_job_active == false"
    );

    backend.write_input(session_id, b"/bin/sleep 0.6\n")?;

    let busy_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_foreground_job = false;
    while Instant::now() < busy_deadline {
        let _ = backend.poll_events();
        if backend
            .session_liveness(session_id)
            .is_some_and(|liveness| liveness.foreground_job_active)
        {
            saw_foreground_job = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_foreground_job,
        "expected running /bin/sleep to report foreground_job_active == true via tcgetpgrp"
    );

    let done_deadline = Instant::now() + Duration::from_secs(5);
    let mut returned_to_shell = false;
    while Instant::now() < done_deadline {
        let _ = backend.poll_events();
        if backend
            .session_liveness(session_id)
            .is_some_and(|liveness| !liveness.foreground_job_active)
        {
            returned_to_shell = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        returned_to_shell,
        "expected interactive zsh to report foreground_job_active == false after /bin/sleep exits"
    );

    backend.close_session(session_id)?;
    assert_eq!(backend.session_liveness(session_id), None);

    // Non-interactive `sh -c` command must report foreground_job_active == true while running.
    let command_session_id = SessionId::new(43);
    backend.spawn_session(SessionSpawnConfig {
        session_id: command_session_id,
        host_id: HostId::new("mbp"),
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), "/bin/sleep 0.5".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
    })?;
    let command_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_command_active = false;
    while Instant::now() < command_deadline {
        let _ = backend.poll_events();
        if backend
            .session_liveness(command_session_id)
            .is_some_and(|liveness| liveness.foreground_job_active)
        {
            saw_command_active = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_command_active,
        "expected non-interactive `sh -c` command to report foreground_job_active == true"
    );
    backend.close_session(command_session_id)?;
    Ok(())
}

#[test]
fn cockpit_runtime_end_to_end_switches_multiple_real_local_pty_sessions() -> Result<(), CoreError> {
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let host_id = HostId::new("mbp");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id.clone(), "MacBook Pro"),
        LocalPtySessionBackend::new(),
        initial_size,
        GhosttyTerminalBackend::new,
    );

    // Use explicit /bin/sh so user shell dotfiles cannot introduce CI flakiness.
    let s1 = runtime.spawn_session(
        &host_id,
        "shell-1".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;
    let s2 = runtime.spawn_session(
        &host_id,
        "shell-2".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;

    assert_eq!(runtime.controller().active_session_id(), Some(s2));
    assert_eq!(runtime.focus_session_by_number(1)?, s1);
    assert_eq!(runtime.focus_next_session(), Some(s2));
    assert_eq!(runtime.focus_previous_session(), Some(s1));

    // Command output differs from input so PTY local echo cannot cause a false pass.
    runtime.send_paste_to_active("printf 'CB_%s_OK\\n' SESSION_ONE")?;
    runtime.send_key_to_active(&TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    })?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_marker = false;
    while Instant::now() < deadline {
        runtime.pump_events()?;
        if let Some(text) = runtime.active_visible_text()?
            && text.contains("CB_SESSION_ONE_OK")
        {
            saw_marker = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(
        saw_marker,
        "expected Session 1 Ghostty VT snapshot to contain CB_SESSION_ONE_OK"
    );

    runtime.close_session(s1)?;
    runtime.close_session(s2)?;
    assert!(runtime.controller().sessions().is_empty());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn local_pty_session_backend_tracks_live_working_directory_without_osc7() -> Result<(), CoreError> {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sandbox_root = std::env::temp_dir().join(format!("cb-pty-cwd-{unique}"));
    let dir_a = sandbox_root.join("alpha");
    let dir_b = sandbox_root.join("beta");
    std::fs::create_dir_all(&dir_a)
        .map_err(|err| CoreError::backend("create dir_a", err.to_string()))?;
    std::fs::create_dir_all(&dir_b)
        .map_err(|err| CoreError::backend("create dir_b", err.to_string()))?;

    let canonical_a = std::fs::canonicalize(&dir_a)
        .map_err(|err| CoreError::backend("canonicalize dir_a", err.to_string()))?
        .to_string_lossy()
        .into_owned();
    let canonical_b = std::fs::canonicalize(&dir_b)
        .map_err(|err| CoreError::backend("canonicalize dir_b", err.to_string()))?
        .to_string_lossy()
        .into_owned();

    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let host_id = HostId::new("mbp");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id.clone(), "MacBook Pro"),
        LocalPtySessionBackend::new(),
        initial_size,
        GhosttyTerminalBackend::new,
    );

    // Spawn plain `/bin/sh` with `working_directory: None` (matching startup / + New local sessions)
    // and verify macOS `proc_pidinfo` populates initial cwd and live `cd` updates without OSC 7.
    let session_id = runtime.spawn_session(
        &host_id,
        "sh-cwd".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        None,
    )?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref()),
        None
    );

    let init_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_initial_cwd = false;
    let mut now_ms = 0_u64;
    while Instant::now() < init_deadline {
        now_ms = now_ms.saturating_add(1_000);
        let _ = runtime.pump_events_at(now_ms)?;
        if runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref())
            .is_some_and(|dir| !dir.is_empty())
        {
            saw_initial_cwd = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_initial_cwd,
        "expected LocalPtySessionBackend::session_working_directory to populate initial cwd when spawned with None"
    );

    runtime.send_paste_to_active(&format!(
        "cd '{canonical_a}' && cd '{canonical_b}' && printf 'CB_CD_%s\\n' OK"
    ))?;
    runtime.send_key_to_active(&TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    })?;

    let cd_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_updated_cwd = false;
    while Instant::now() < cd_deadline {
        now_ms = now_ms.saturating_add(1_000);
        let _ = runtime.pump_events_at(now_ms)?;
        if runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref())
            == Some(canonical_b.as_str())
        {
            saw_updated_cwd = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_updated_cwd,
        "expected Session.working_directory to update to {canonical_b:?} without OSC 7, got {:?}",
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref())
    );

    runtime.close_session(session_id)?;
    assert_eq!(
        runtime
            .session_backend()
            .session_working_directory(session_id),
        None
    );

    let _ = std::fs::remove_dir_all(&sandbox_root);
    Ok(())
}
