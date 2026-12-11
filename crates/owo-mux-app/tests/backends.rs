use std::time::{Duration, Instant};

use owo_mux_app::{GhosttyTerminalBackend, LocalPtySessionBackend};
use owo_mux_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, MAX_OSC52_CLIPBOARD_BYTES,
    OSC_7501_CAPABILITY_RESPONSE, ProgramStatusEvent, ProgramStatusState, SessionBackend,
    SessionId, SessionOutputEvent, SessionProcessLiveness, SessionSpawnConfig,
    ShellIntegrationEvent, TerminalBackend, TerminalCellPoint, TerminalEvent, TerminalKeyInput,
    TerminalProgressState, TerminalRgb, TerminalSelection, TerminalSelectionMode, TerminalSize,
    extract_selected_text,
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

    assert_eq!(terminal.visible_text()?, "hi漢a");
    assert!(terminal.bracketed_paste_enabled()?);
    assert!(terminal.application_cursor_keys_enabled()?);
    assert!(terminal.focus_reporting_enabled()?);

    let snapshot = terminal.snapshot()?;
    assert_eq!(snapshot.cols, 30);
    assert_eq!(snapshot.rows, 6);
    assert_eq!(snapshot.cursor.row, 0);

    let row0 = snapshot
        .row_cells(0)
        .ok_or_else(|| CoreError::backend("test", "missing row 0"))?;
    let mut buf = [0u8; 4];
    assert_eq!(snapshot.cell_text(&row0[0], &mut buf), "h");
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
    assert_eq!(snapshot.cell_text(&row0[2], &mut buf), "漢");
    assert_eq!(row0[2].display_width, 2);
    assert_eq!(row0[3].display_width, 0);
    assert_eq!(snapshot.cell_text(&row0[4], &mut buf), "a");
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

    for byte in b"\x1b]7501;?\x1b\\" {
        terminal.feed_bytes(&[*byte])?;
    }
    terminal.feed_bytes(
        b"\x1b]7501;state=blocked:kind=permission:msg=QWxsb3c=\x07\x1b]133;C\x07\x1b]9;4;4;55\x07\x1b]9;Codex ready\x07\x1b]777;notify;Codex;Check diff\x1b\\\x1b]133;D;0\x1b\\\x1bPtmux;\x1b\x1b]7501;state=working\x07\x1b\\ok",
    )?;

    assert_eq!(terminal.visible_text()?, "ok");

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
        host_id: HostId::new("local"),
        title: Some("sh-test".into()),
        program: Some("/bin/sh".into()),
        args: Vec::new(),
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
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
        host_id: HostId::new("local"),
        title: None,
        program: Some("/bin/zsh".into()),
        args: vec!["-f".into(), "-i".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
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

    let command_session_id = SessionId::new(43);
    backend.spawn_session(SessionSpawnConfig {
        session_id: command_session_id,
        host_id: HostId::new("local"),
        title: None,
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), "/bin/sleep 0.5".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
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
    let host_id = HostId::new("local");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id.clone(), "Local"),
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
    let host_id = HostId::new("local");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id.clone(), "Local"),
        LocalPtySessionBackend::new(),
        initial_size,
        GhosttyTerminalBackend::new,
    );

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

fn encode_base64_for_osc52_test(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(char::from(TABLE[usize::from(b0 >> 2)]));
        out.push(char::from(
            TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))],
        ));
        if chunk.len() > 1 {
            out.push(char::from(
                TABLE[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))],
            ));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[usize::from(b2 & 0x3F)]));
        } else {
            out.push('=');
        }
    }
    out
}

#[test]
fn ghostty_terminal_backend_tracks_soft_wrapped_rows_and_extracts_clean_selection()
-> Result<(), CoreError> {
    let size = TerminalSize::new(10, 6, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(size)?;

    terminal.feed_bytes(b"0123456789abcd\r\nhard line\r\n")?;
    let snapshot = terminal.snapshot()?;
    assert!(snapshot.row_meta[0].wrapped);
    assert!(!snapshot.row_meta[1].wrapped);
    assert!(!snapshot.row_meta[2].wrapped);

    let line_sel = TerminalSelection::new(
        TerminalCellPoint { col: 1, row: 1 },
        TerminalCellPoint { col: 1, row: 1 },
        TerminalSelectionMode::Line,
    );
    assert_eq!(
        extract_selected_text(&snapshot, &line_sel),
        "0123456789abcd"
    );

    let all = TerminalSelection::select_all(&snapshot);
    assert!(all.is_some());
    if let Some(sel) = all {
        assert_eq!(
            extract_selected_text(&snapshot, &sel),
            "0123456789abcd\nhard line"
        );
    }
    Ok(())
}

fn wait_for_foreground_active(
    backend: &mut LocalPtySessionBackend,
    session_id: SessionId,
    expected: bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let _ = backend.poll_events();
        if backend
            .session_liveness(session_id)
            .is_some_and(|liveness| liveness.foreground_job_active == expected)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn local_pty_liveness_handles_interactive_lic_exec_zsh_and_tail_exec_commands()
-> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;

    let wrapper_id = SessionId::new(101);
    backend.spawn_session(SessionSpawnConfig {
        session_id: wrapper_id,
        host_id: HostId::new("devbox"),
        title: Some("agy-wrapper".into()),
        program: Some("/bin/zsh".into()),
        args: vec!["-fic".into(), "/bin/sleep 0.5; exec /bin/zsh -f -i".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
    })?;

    assert!(
        wait_for_foreground_active(&mut backend, wrapper_id, true),
        "expected `-fic \"/bin/sleep 0.5; exec zsh\"` to report foreground_job_active == true during sleep"
    );
    assert!(
        wait_for_foreground_active(&mut backend, wrapper_id, false),
        "expected `-fic \"...; exec zsh\"` to report foreground_job_active == false once interactive shell takes over"
    );

    backend.write_input(wrapper_id, b"/bin/sleep 0.5\n")?;
    assert!(
        wait_for_foreground_active(&mut backend, wrapper_id, true),
        "expected follow-up job after `exec zsh` to report foreground_job_active == true"
    );
    assert!(
        wait_for_foreground_active(&mut backend, wrapper_id, false),
        "expected follow-up job completion to return foreground_job_active == false"
    );
    backend.close_session(wrapper_id)?;

    #[cfg(target_os = "macos")]
    {
        let tail_exec_id = SessionId::new(102);
        backend.spawn_session(SessionSpawnConfig {
            session_id: tail_exec_id,
            host_id: HostId::new("devbox"),
            title: None,
            program: Some("/bin/zsh".into()),
            args: vec!["-fic".into(), "/bin/sleep 0.5".into()],
            working_directory: Some("/tmp".into()),
            initial_size,
            extra_env: Default::default(),
        })?;
        assert!(
            wait_for_foreground_active(&mut backend, tail_exec_id, true),
            "expected tail-exec'd `zsh -fic \"/bin/sleep 0.5\"` to report foreground_job_active == true"
        );
        backend.close_session(tail_exec_id)?;
    }

    Ok(())
}

fn capture_pty_pwd(
    backend: &mut LocalPtySessionBackend,
    session_id: SessionId,
    working_directory: Option<String>,
) -> Result<String, CoreError> {
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("devbox"),
        title: Some("tilde-check".into()),
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), "printf 'CB_PWD=%s\\n' \"$(pwd -P)\"".into()],
        working_directory,
        initial_size,
        extra_env: Default::default(),
    })?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut captured = Vec::new();
    let mut saw_exit = false;
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            match event {
                SessionOutputEvent::Output {
                    session_id: id,
                    bytes,
                } if id == session_id => captured.extend_from_slice(&bytes),
                SessionOutputEvent::Exited { session_id: id, .. } if id == session_id => {
                    saw_exit = true;
                }
                _ => {}
            }
        }
        if saw_exit {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    backend.close_session(session_id)?;
    Ok(String::from_utf8_lossy(&captured).into_owned())
}

#[test]
fn ghostty_terminal_backend_surfaces_write_only_osc52_and_enforces_size_cap()
-> Result<(), CoreError> {
    let size = TerminalSize::new(40, 8, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(size)?;

    let hello_seq = format!(
        "\x1b]52;c;{}\x07\x1b]52;;{}\x1b\\",
        encode_base64_for_osc52_test(b"hello tmux"),
        encode_base64_for_osc52_test(b"default target"),
    );
    terminal.feed_bytes(hello_seq.as_bytes())?;
    let events = terminal.drain_events();
    assert!(events.contains(&TerminalEvent::ClipboardWrite("hello tmux".into())));
    assert!(events.contains(&TerminalEvent::ClipboardWrite("default target".into())));

    let primary_seq = format!(
        "\x1b]52;p;{}\x07",
        encode_base64_for_osc52_test(b"primary-only")
    );
    terminal.feed_bytes(primary_seq.as_bytes())?;
    assert!(
        !terminal
            .drain_events()
            .iter()
            .any(|event| matches!(event, TerminalEvent::ClipboardWrite(_)))
    );

    let exact_limit_text = "a".repeat(MAX_OSC52_CLIPBOARD_BYTES);
    let exact_seq = format!(
        "\x1b]52;c;{}\x1b\\",
        encode_base64_for_osc52_test(exact_limit_text.as_bytes())
    );
    terminal.feed_bytes(exact_seq.as_bytes())?;
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::ClipboardWrite(exact_limit_text)]
    );

    let over_limit_text = "b".repeat(MAX_OSC52_CLIPBOARD_BYTES + 1);
    let over_seq = format!(
        "\x1b]52;c;{}\x1b\\",
        encode_base64_for_osc52_test(over_limit_text.as_bytes())
    );
    terminal.feed_bytes(over_seq.as_bytes())?;
    assert!(
        !terminal
            .drain_events()
            .iter()
            .any(|event| matches!(event, TerminalEvent::ClipboardWrite(_)))
    );

    terminal.feed_bytes(b"\x1b]52;c;?\x07\x1b]52;;?\x1b\\")?;
    let read_events = terminal.drain_events();
    assert!(
        !read_events.iter().any(|event| matches!(
            event,
            TerminalEvent::ClipboardWrite(_) | TerminalEvent::PtyWrite(_)
        )),
        "OSC 52 read query must remain disabled; got {read_events:?}"
    );
    Ok(())
}

#[test]
fn local_pty_expands_tilde_working_directory_and_validates_explicit_program()
-> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;

    let empty_err = backend.spawn_session(SessionSpawnConfig {
        session_id: SessionId::new(201),
        host_id: HostId::new("devbox"),
        title: None,
        program: Some("   ".into()),
        args: Vec::new(),
        working_directory: None,
        initial_size,
        extra_env: Default::default(),
    });
    assert_eq!(
        empty_err,
        Err(CoreError::backend(
            "spawn local pty",
            "program cannot be empty"
        ))
    );

    let home = std::env::var("HOME")
        .map_err(|err| CoreError::backend("read HOME in test", err.to_string()))?;
    let expected_home = std::fs::canonicalize(&home)
        .map_err(|err| CoreError::backend("canonicalize HOME", err.to_string()))?
        .to_string_lossy()
        .into_owned();

    let blank_output = capture_pty_pwd(&mut backend, SessionId::new(202), Some("   ".into()))?;
    let expected_home_marker = format!("CB_PWD={expected_home}");
    assert!(
        blank_output.contains(&expected_home_marker),
        "expected blank cwd to fall back to {expected_home_marker:?}, got {blank_output:?}"
    );

    let library_path = std::path::Path::new(&home).join("Library");
    let (tilde_arg, expected_path) = if library_path.is_dir() {
        let canonical = std::fs::canonicalize(&library_path)
            .map_err(|err| CoreError::backend("canonicalize ~/Library", err.to_string()))?
            .to_string_lossy()
            .into_owned();
        ("~/Library".to_string(), canonical)
    } else {
        ("~/".to_string(), expected_home)
    };
    let tilde_output = capture_pty_pwd(&mut backend, SessionId::new(203), Some(tilde_arg))?;
    let expected_marker = format!("CB_PWD={expected_path}");
    assert!(
        tilde_output.contains(&expected_marker),
        "expected tilde-expanded cwd marker {expected_marker:?}, got {tilde_output:?}"
    );
    Ok(())
}

#[test]
fn ghostty_tail_visible_lines_reads_bottom_rows_and_preserves_snapshot() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 12, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(size)?;

    let empty_snap = terminal.snapshot_shared()?;
    assert_eq!(
        owo_mux_core::ViewportObserver::tail_visible_lines(&empty_snap, 0),
        Vec::<String>::new()
    );
    assert_eq!(
        owo_mux_core::ViewportObserver::tail_visible_lines(&empty_snap, 8),
        Vec::<String>::new()
    );
    drop(empty_snap);

    terminal.feed_bytes(b"line 0\r\nopus \xe2\x94\x82 ctx 27% \xe2\x94\x82 2 subagents")?;
    let snap1 = terminal.snapshot_shared()?;
    assert_eq!(
        owo_mux_core::ViewportObserver::tail_visible_lines(&snap1, 4),
        vec![
            "line 0".to_string(),
            "opus │ ctx 27% │ 2 subagents".to_string(),
        ]
    );
    drop(snap1);

    let mut partial_terminal = GhosttyTerminalBackend::new(size)?;
    let mut partial_payload = String::new();
    for idx in 0..10 {
        if idx > 0 {
            partial_payload.push_str("\r\n");
        }
        partial_payload.push_str(&format!("partial-{idx:02}"));
    }
    partial_terminal.feed_bytes(partial_payload.as_bytes())?;
    let partial_snap = partial_terminal.snapshot_shared()?;
    assert_eq!(
        owo_mux_core::ViewportObserver::tail_visible_lines(&partial_snap, 4),
        vec![
            "partial-06".to_string(),
            "partial-07".to_string(),
            "partial-08".to_string(),
            "partial-09".to_string(),
        ]
    );

    let mut scroll_payload = String::new();
    for idx in 0..20 {
        scroll_payload.push_str(&format!("row-{idx:02}\r\n"));
    }
    scroll_payload.push_str("footer ctx 64%");
    terminal.feed_bytes(scroll_payload.as_bytes())?;

    let scrolled_snap = terminal.snapshot_shared()?;
    let tail = owo_mux_core::ViewportObserver::tail_visible_lines(&scrolled_snap, 4);
    drop(scrolled_snap);
    assert_eq!(
        tail,
        vec![
            "row-17".to_string(),
            "row-18".to_string(),
            "row-19".to_string(),
            "footer ctx 64%".to_string(),
        ]
    );

    let snapshot = terminal.snapshot()?;
    assert_eq!(snapshot.rows, 12);
    assert_eq!(snapshot.cols, 80);

    assert!(terminal.is_viewport_at_bottom()?);
    terminal.scroll_viewport(owo_mux_core::TerminalScroll::Top)?;
    assert!(!terminal.is_viewport_at_bottom()?);
    terminal.scroll_viewport(owo_mux_core::TerminalScroll::Bottom)?;
    assert!(terminal.is_viewport_at_bottom()?);
    Ok(())
}

#[test]
fn ghostty_terminal_backend_queries_osc8_hyperlinks_across_cells_wide_glyphs_and_scrollback()
-> Result<(), CoreError> {
    let size = TerminalSize::new(40, 4, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(size)?;

    let long_url = format!("https://example.com/{}", "a".repeat(600));
    let payload = format!(
        "go \x1b]8;;https://example.com/docs\x07docs\x1b]8;;\x07 \x1b]8;;https://example.com/cjk\x07漢\x1b]8;;\x07 \x1b]8;;{long_url}\x07L\x1b]8;;\x07\r\nline1\r\nline2\r\nline3\r\nline4\r\nline5"
    );
    terminal.feed_bytes(payload.as_bytes())?;

    assert_eq!(terminal.hyperlink_at(0, 0)?, None);
    assert_eq!(terminal.hyperlink_at(99, 0)?, None);
    assert_eq!(terminal.hyperlink_at(0, 99)?, None);

    terminal.scroll_viewport(owo_mux_core::TerminalScroll::Top)?;
    assert_eq!(terminal.hyperlink_at(0, 0)?, None);
    assert_eq!(
        terminal.hyperlink_at(3, 0)?.as_deref(),
        Some("https://example.com/docs")
    );
    assert_eq!(
        terminal.hyperlink_at(6, 0)?.as_deref(),
        Some("https://example.com/docs")
    );
    assert_eq!(terminal.hyperlink_at(7, 0)?, None);
    assert_eq!(
        terminal.hyperlink_at(8, 0)?.as_deref(),
        Some("https://example.com/cjk")
    );
    assert_eq!(
        terminal.hyperlink_at(9, 0)?.as_deref(),
        Some("https://example.com/cjk")
    );
    assert_eq!(
        terminal.hyperlink_at(11, 0)?.as_deref(),
        Some(long_url.as_str())
    );

    let mut oversized_terminal = GhosttyTerminalBackend::new(size)?;
    let oversized_url = format!("https://example.com/{}", "z".repeat(9_000));
    let oversized_payload = format!("\x1b]8;;{oversized_url}\x07X\x1b]8;;\x07");
    oversized_terminal.feed_bytes(oversized_payload.as_bytes())?;
    assert_eq!(oversized_terminal.hyperlink_at(0, 0)?, None);
    Ok(())
}

#[test]
fn ghostty_terminal_backend_extracts_osc133_output_blocks_and_returns_none_without_marks()
-> Result<(), CoreError> {
    let size = TerminalSize::new(40, 5, 8, 16)?;
    let mut unmarked = GhosttyTerminalBackend::new(size)?;
    unmarked.feed_bytes(b"plain line 1\r\nplain line 2\r\n")?;
    assert_eq!(unmarked.output_block_at(Some(0))?, None);
    assert_eq!(unmarked.output_block_at(Some(1))?, None);
    assert_eq!(unmarked.output_block_at(None)?, None);

    let mut top_prompt = GhosttyTerminalBackend::new(size)?;
    top_prompt.feed_bytes(
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    )?;
    assert_eq!(top_prompt.output_block_at(Some(0))?.as_deref(), Some("hi"));
    assert_eq!(top_prompt.output_block_at(Some(1))?.as_deref(), Some("hi"));
    assert_eq!(top_prompt.output_block_at(None)?.as_deref(), Some("hi"));

    let mut terminal = GhosttyTerminalBackend::new(size)?;
    let mut cmd1 = String::from("\x1b]133;A\x07$ \x1b]133;B\x07echo big\r\n\x1b]133;C\x07");
    let mut expected_lines = Vec::new();
    for idx in 0..8 {
        let line = format!("out-{idx:02}");
        expected_lines.push(line.clone());
        cmd1.push_str(&line);
        cmd1.push_str("\r\n");
    }
    cmd1.push_str("\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    terminal.feed_bytes(cmd1.as_bytes())?;

    let expected_block = expected_lines.join("\n");
    assert_eq!(
        terminal.output_block_at(Some(2))?.as_deref(),
        Some(expected_block.as_str())
    );
    assert_eq!(
        terminal.output_block_at(Some(4))?.as_deref(),
        Some(expected_block.as_str())
    );
    assert_eq!(
        terminal.output_block_at(None)?.as_deref(),
        Some(expected_block.as_str())
    );

    terminal.feed_bytes(
        b"echo two\r\n\x1b]133;C\x07cmd2-a\r\ncmd2-b\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    )?;
    assert_eq!(
        terminal.output_block_at(None)?.as_deref(),
        Some("cmd2-a\ncmd2-b")
    );
    Ok(())
}

#[test]
fn local_pty_per_session_channels_prioritize_active_session_and_signal_wakeup()
-> Result<(), CoreError> {
    let (wakeup_signal, wakeup_rx) = owo_mux_app::wakeup_channel();
    let mut backend = LocalPtySessionBackend::with_wakeup_signal(wakeup_signal);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let noisy_id = SessionId::new(301);
    let active_id = SessionId::new(302);

    backend.spawn_session(SessionSpawnConfig {
        session_id: noisy_id,
        host_id: HostId::new("local"),
        title: Some("noisy".into()),
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "i=0; while [ $i -lt 200 ]; do printf 'BG_FLOOD_%04d_XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\\n' $i; i=$((i+1)); done; sleep 1".into(),
        ],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
    })?;
    backend.spawn_session(SessionSpawnConfig {
        session_id: active_id,
        host_id: HostId::new("local"),
        title: Some("active".into()),
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "printf 'CB_ACTIVE_PRIORITY_OK\\n'; sleep 1".into(),
        ],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
    })?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_wakeup = false;
    let mut saw_active_first = false;
    let mut active_bytes = Vec::new();
    while Instant::now() < deadline {
        if wakeup_rx.take_pending() {
            saw_wakeup = true;
        }
        let events = backend.poll_events_prioritized(Some(active_id));
        if let Some(SessionOutputEvent::Output { session_id, .. }) = events.first()
            && session_id == &active_id
        {
            saw_active_first = true;
        }
        for event in events {
            if let SessionOutputEvent::Output { session_id, bytes } = event
                && session_id == active_id
            {
                active_bytes.extend_from_slice(&bytes);
            }
        }
        if String::from_utf8_lossy(&active_bytes).contains("CB_ACTIVE_PRIORITY_OK") && saw_wakeup {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    assert!(saw_wakeup, "expected PTY output to trigger WakeupSignal");
    assert!(
        saw_active_first,
        "expected active session output to drain first ahead of noisy background session"
    );
    assert!(
        String::from_utf8_lossy(&active_bytes).contains("CB_ACTIVE_PRIORITY_OK"),
        "expected active session marker without starvation"
    );
    backend.close_session(noisy_id)?;
    backend.close_session(active_id)?;
    Ok(())
}

/// `sh` script whose `WINCH` trap reports the winsize and which prints `SIZE:` per stdin line.
///
/// A trap interrupts the blocking `read` builtin at once, so delivery doesn't wait on a `sleep` tick.
const WINSIZE_PROBE_SCRIPT: &str = "trap 'printf \"WINCH:%s\\n\" \"$(stty size)\"' WINCH; echo READY; while read line; do printf \"SIZE:%s\\n\" \"$(stty size)\"; done";

/// Generous hang guard for PTY round trips; tests exit as soon as their condition holds.
const PTY_WAIT: Duration = Duration::from_secs(20);

/// Appends `session_id` output to `output` until `done(output)` holds or `PTY_WAIT` elapses.
fn pump_pty_until(
    backend: &mut LocalPtySessionBackend,
    session_id: SessionId,
    output: &mut String,
    done: impl Fn(&str) -> bool,
) {
    let deadline = Instant::now() + PTY_WAIT;
    while Instant::now() < deadline && !done(output) {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                output.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if !done(output) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn spawn_winsize_probe(
    backend: &mut LocalPtySessionBackend,
    session_id: SessionId,
    initial_size: TerminalSize,
) -> Result<(), CoreError> {
    let cwd = std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .ok();
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("local"),
        title: None,
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), WINSIZE_PROBE_SCRIPT.into()],
        working_directory: cwd,
        initial_size,
        extra_env: Default::default(),
    })?;
    let mut output = String::new();
    pump_pty_until(backend, session_id, &mut output, |out| {
        out.contains("READY")
    });
    assert!(
        output.contains("READY"),
        "expected shell trap to arm before the winsize checks, got {output:?}"
    );
    Ok(())
}

/// The kernel only raises `SIGWINCH` when the winsize changes, so any trap proves the bounce reached the PTY;
/// whether the 28x91 bounce is seen on its own depends on scheduling.
#[test]
fn local_pty_force_redraw_triggers_sigwinch_and_restores_exact_winsize() -> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(250);
    let initial_size = TerminalSize::new(92, 28, 8, 19)?;
    spawn_winsize_probe(&mut backend, session_id, initial_size)?;

    backend.force_redraw_session(session_id, initial_size)?;

    let mut output = String::new();
    pump_pty_until(&mut backend, session_id, &mut output, |out| {
        out.contains("WINCH:28 92")
    });
    assert!(
        output.contains("WINCH:28 92"),
        "expected SIGWINCH trap to observe restored exact 28x92 winsize, got {output:?}"
    );

    backend.write_input(session_id, b"\n")?;
    pump_pty_until(&mut backend, session_id, &mut output, |out| {
        out.contains("SIZE:")
    });
    assert!(
        output.contains("SIZE:28 92"),
        "expected settled winsize 28x92 after the bounce, got {output:?}"
    );

    let unknown_id = SessionId::new(9999);
    assert_eq!(
        backend.force_redraw_session(unknown_id, initial_size),
        Err(CoreError::UnknownSession(unknown_id))
    );
    backend.close_session(session_id)?;
    Ok(())
}

/// Waits at least 250 ms so a restore that wasn't cancelled lands before the probe; a slow run only waits longer.
#[test]
fn local_pty_resize_cancels_pending_redraw_restore() -> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(251);
    let initial_size = TerminalSize::new(92, 28, 8, 19)?;
    let resized_size = TerminalSize::new(110, 30, 8, 19)?;
    spawn_winsize_probe(&mut backend, session_id, initial_size)?;

    let redraw_at = Instant::now();
    backend.force_redraw_session(session_id, initial_size)?;
    backend.resize_session(session_id, resized_size)?;

    let mut output = String::new();
    pump_pty_until(&mut backend, session_id, &mut output, |out| {
        out.contains("WINCH:30 110")
    });
    assert!(
        output.contains("WINCH:30 110"),
        "expected explicit resize to reach child, got {output:?}"
    );

    pump_pty_until(&mut backend, session_id, &mut output, |_| {
        redraw_at.elapsed() >= Duration::from_millis(250)
    });
    backend.write_input(session_id, b"\n")?;
    pump_pty_until(&mut backend, session_id, &mut output, |out| {
        out.contains("SIZE:")
    });
    assert!(
        output.contains("SIZE:30 110"),
        "pending redraw restore must be cancelled by newer resize, got {output:?}"
    );
    backend.close_session(session_id)?;
    Ok(())
}

#[test]
fn local_pty_injects_owo_mux_session_id_and_tracks_session_pid_ownership() -> Result<(), CoreError>
{
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(42);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let cwd = std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .ok();
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("local"),
        title: Some("Env Probe".into()),
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "printf 'SID=%s\\n' \"$OWO_MUX_SESSION_ID\"; sleep 0.3".into(),
        ],
        working_directory: cwd,
        initial_size,
        extra_env: Default::default(),
    })?;

    let sessions_provider = backend.active_pty_sessions_provider();
    let snapshot = sessions_provider().ok_or_else(|| {
        CoreError::backend("test", "expected active_pty_sessions_provider snapshot")
    })?;
    assert!(
        snapshot
            .session_by_root_pid
            .values()
            .any(|&id| id == session_id),
        "expected live local PTY child PID to map to {session_id}, got {snapshot:?}"
    );
    assert!(
        snapshot
            .session_by_root_pid
            .keys()
            .all(|pid| snapshot.root_pids.contains(pid))
    );

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut output = String::new();
    while Instant::now() < deadline && !output.contains("SID=42") {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                output.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if !output.contains("SID=42") {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    assert!(
        output.contains("SID=42"),
        "expected OWO_MUX_SESSION_ID=42 in local PTY child env, got {output:?}"
    );

    backend.close_session(session_id)?;
    Ok(())
}

#[test]
fn local_pty_injects_coupled_driver_extra_env_vars() -> Result<(), CoreError> {
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(699);
    let mut extra_env = std::collections::BTreeMap::new();
    extra_env.insert("OWO_COUPLED_SESSION_ID".to_string(), "77".to_string());
    extra_env.insert("OWO_COUPLED_SURFACE".to_string(), "pixel".to_string());
    extra_env.insert(
        "OWO_COUPLED_URL".to_string(),
        "owo-ui://pixel/".to_string(),
    );
    extra_env.insert(
        "OWO_MUX_CONTROL_SOCK".to_string(),
        "/Volumes/Tabletop/.tmp/699-test.sock".to_string(),
    );

    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("local"),
        title: Some("coupled-pixel".into()),
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "printf 'COUPLED=%s|%s|%s|%s\\n' \"$OWO_COUPLED_SESSION_ID\" \"$OWO_COUPLED_SURFACE\" \"$OWO_COUPLED_URL\" \"$OWO_MUX_CONTROL_SOCK\"".into(),
        ],
        working_directory: None,
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env,
    })?;

    let expected = "COUPLED=77|pixel|owo-ui://pixel/|/Volumes/Tabletop/.tmp/699-test.sock";
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = String::new();
    while Instant::now() < deadline && !output.contains(expected) {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: sid,
                bytes,
            } = event
                && sid == session_id
            {
                output.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        output.contains(expected),
        "expected coupled env vars in local PTY child, got {output:?}"
    );
    backend.close_session(session_id)?;
    Ok(())
}

/// ≈600 KiB of `seq` output; the 10 MiB byte-budget burst lives in the drain unit tests because macOS PTY reads are ~1 KiB.
/// Each poll scans only the new tail, so the loop stays cheap and does not starve sibling PTY tests.
#[test]
fn local_pty_output_burst_drains_in_budgeted_ordered_polls_with_input_between()
-> Result<(), CoreError> {
    const LAST_LINE: u32 = 100_000;
    const MAX_BYTES_PER_POLL: usize = 512 * 1024 + 64 * 1024;
    let mut backend = LocalPtySessionBackend::new();
    let session_id = SessionId::new(356);
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("local"),
        title: Some("burst".into()),
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            format!("stty -echo; seq 1 {LAST_LINE}; read reply; echo REPLY:$reply; sleep 1"),
        ],
        working_directory: Some("/tmp".into()),
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env: Default::default(),
    })?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut output = Vec::new();
    let mut output_polls = 0usize;
    let mut input_written_at: Option<usize> = None;
    while Instant::now() < deadline {
        let polled: Vec<u8> = backend
            .poll_events_prioritized(Some(session_id))
            .into_iter()
            .filter_map(|event| match event {
                SessionOutputEvent::Output { bytes, .. } => Some(bytes),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            polled.len() <= MAX_BYTES_PER_POLL,
            "one poll drained {} bytes, over the per-frame budget",
            polled.len()
        );
        if !polled.is_empty() {
            output_polls += 1;
        }
        output.extend_from_slice(&polled);
        if output_polls == 1 && input_written_at.is_none() {
            backend.write_input(session_id, b"ping\r")?;
            input_written_at = Some(output.len());
        }
        let tail_start = output
            .len()
            .saturating_sub(polled.len() + b"REPLY:ping".len());
        if output[tail_start..]
            .windows(b"REPLY:ping".len())
            .any(|window| window == b"REPLY:ping")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    backend.close_session(session_id)?;

    let text = String::from_utf8_lossy(&output);
    let (burst, _) = text
        .split_once("REPLY:ping")
        .ok_or_else(|| CoreError::backend("burst test", "reply after burst never arrived"))?;
    let numbers: Vec<u32> = burst
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').parse().ok())
        .collect();
    assert!(
        numbers.iter().copied().eq(1..=LAST_LINE),
        "burst lines must arrive complete and in order (got {})",
        numbers.len()
    );
    assert!(
        input_written_at.is_some_and(|written_at| written_at < burst.len()),
        "input must be written while the burst is still draining"
    );
    assert!(output_polls > 1, "burst must span several polls");
    Ok(())
}

#[test]
fn ghostty_debug_benchmark_suite_parses_vt_through_ghostty() -> Result<(), CoreError> {
    let report = owo_mux_app::run_ghostty_debug_benchmark_suite()?;
    let vt = report.results.first();
    assert_eq!(vt.map(|m| m.name.as_str()), Some("vt_parse_throughput"));
    let label = vt.map(|m| m.value_label.as_str()).unwrap_or_default();
    assert!(!label.starts_with("error:"), "ghostty feed failed: {label}");
    eprintln!("vt_parse_throughput via ghostty: {label}");
    Ok(())
}
