use std::time::{Duration, Instant};

use code_buddy_app::{GhosttyTerminalBackend, LocalPtySessionBackend};
use code_buddy_core::{
    CoreError, HostId, SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig,
    TerminalBackend, TerminalEvent, TerminalRgb, TerminalSize,
};

#[test]
fn ghostty_terminal_backend_renders_ansi_colors_title_bell_modes_and_resize()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(30, 6, 8, 16)?;
    let mut terminal = GhosttyTerminalBackend::new(initial_size)?;

    terminal
        .feed_bytes(b"\x1b[1;38;2;255;128;64mhi\x1b[0m\x1b]0;codex\x07\x07\x1b[?2004h\x1b[?1h")?;

    assert_eq!(terminal.visible_text()?, "hi");
    assert!(terminal.bracketed_paste_enabled());
    assert!(terminal.application_cursor_keys_enabled());

    let snapshot = terminal.snapshot()?;
    assert_eq!(snapshot.cols, 30);
    assert_eq!(snapshot.rows, 6);
    assert_eq!(snapshot.cursor.col, 2);
    assert_eq!(snapshot.cursor.row, 0);
    let first_cell = &snapshot.rows_data[0].cells[0];
    assert_eq!(first_cell.text, "h");
    assert!(first_cell.style.bold);
    assert_eq!(
        first_cell.style.fg,
        Some(TerminalRgb {
            r: 255,
            g: 128,
            b: 64
        })
    );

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
fn local_pty_session_backend_spawns_shell_exchanges_io_resizes_and_closes() -> Result<(), CoreError>
{
    let mut backend = LocalPtySessionBackend::new();
    let unknown_id = SessionId::new(999);
    assert_eq!(
        backend.write_input(unknown_id, b"hi"),
        Err(CoreError::UnknownSession(unknown_id))
    );

    let session_id = SessionId::new(1);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    backend.spawn_session(SessionSpawnConfig {
        session_id,
        host_id: HostId::new("mbp"),
        program: Some("/bin/sh".into()),
        args: Vec::new(),
        working_directory: Some("/tmp".into()),
        initial_size,
    })?;

    let resized = TerminalSize::new(100, 30, 8, 16)?;
    backend.resize_session(session_id, resized)?;
    backend.write_input(session_id, b"printf 'CB_PTY_OK\\n'; exit 0\n")?;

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
    use code_buddy_core::{CockpitRuntime, Host, KeyModifiers, TerminalKeyInput};

    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
        LocalPtySessionBackend::new(),
        initial_size,
        GhosttyTerminalBackend::new,
    );

    let s1 = runtime.spawn_local_session("shell-1".into(), Some("/tmp".into()))?;
    let s2 = runtime.spawn_local_session("shell-2".into(), Some("/tmp".into()))?;

    assert_eq!(runtime.controller().active_session_id(), Some(s2));
    assert_eq!(runtime.controller_mut().focus_session_by_number(1)?, s1);
    assert_eq!(runtime.controller_mut().focus_next_session(), Some(s2));
    assert_eq!(runtime.controller_mut().focus_previous_session(), Some(s1));

    // Type via key + paste into Session 1 and verify Ghostty VT renders the shell output.
    runtime.send_paste_to_active("echo CB_SESSION_ONE_OK")?;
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
