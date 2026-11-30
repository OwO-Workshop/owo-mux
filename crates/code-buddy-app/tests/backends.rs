use std::time::{Duration, Instant};

use code_buddy_app::{GhosttyTerminalBackend, LocalPtySessionBackend};
use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, SessionBackend, SessionId,
    SessionOutputEvent, SessionSpawnConfig, TerminalBackend, TerminalEvent, TerminalKeyInput,
    TerminalRgb, TerminalSize,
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
