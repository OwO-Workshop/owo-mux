#![cfg(feature = "sim")]

use code_buddy_core::{
    CoreError, HostId, SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig,
    SimSessionBackend, SimTerminalBackend, TerminalBackend, TerminalEvent, TerminalSize,
};

#[test]
fn terminal_size_rejects_zero_dimensions_on_both_axes() -> Result<(), CoreError> {
    assert_eq!(
        TerminalSize::new(0, 24, 8, 16),
        Err(CoreError::InvalidTerminalSize { cols: 0, rows: 24 })
    );
    assert_eq!(
        TerminalSize::new(80, 0, 8, 16),
        Err(CoreError::InvalidTerminalSize { cols: 80, rows: 0 })
    );

    let valid = TerminalSize::new(80, 24, 8, 16)?;
    assert_eq!(valid.cols(), 80);
    assert_eq!(valid.rows(), 24);
    Ok(())
}

#[test]
fn sim_terminal_backend_parses_text_bell_osc_title_clear_and_resize() -> Result<(), CoreError> {
    let initial_size = TerminalSize::new(20, 4, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(initial_size);

    // Unterminated OSC must not emit a bogus TitleChanged event.
    terminal.feed_bytes(b"\x1b]0;partial")?;
    assert!(terminal.drain_events().is_empty());

    terminal.feed_bytes(b"hello\r\nworld\x07\x1b]0;agy-session\x07")?;

    let events = terminal.drain_events();
    assert_eq!(
        events,
        vec![
            TerminalEvent::Bell,
            TerminalEvent::TitleChanged("agy-session".into()),
        ]
    );
    assert!(terminal.drain_events().is_empty());

    let snapshot = terminal.snapshot()?;
    assert_eq!(snapshot.cols, 20);
    assert_eq!(snapshot.rows, 4);
    assert_eq!(snapshot.cursor.row, 1);
    assert_eq!(snapshot.cursor.col, 5);
    assert_eq!(terminal.visible_text()?, "hello\nworld");

    terminal.feed_bytes(b"\x1b[2Jfresh")?;
    assert_eq!(terminal.visible_text()?, "fresh");

    let resized = TerminalSize::new(40, 10, 8, 16)?;
    terminal.resize(resized)?;
    assert_eq!(terminal.size(), resized);
    assert_eq!(terminal.snapshot()?.rows, 10);
    Ok(())
}

#[test]
fn sim_session_backend_records_io_resizes_and_rejects_unknown_or_duplicate_sessions()
-> Result<(), CoreError> {
    let mut backend = SimSessionBackend::new();
    let session_id = SessionId::new(1);
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;

    assert_eq!(
        backend.write_input(session_id, b"ls\n"),
        Err(CoreError::UnknownSession(session_id))
    );
    assert_eq!(
        backend.resize_session(session_id, initial_size),
        Err(CoreError::UnknownSession(session_id))
    );
    assert_eq!(
        backend.close_session(session_id),
        Err(CoreError::UnknownSession(session_id))
    );

    let spawn_config = SessionSpawnConfig {
        session_id,
        host_id: HostId::new("mbp"),
        title: Some("zsh".into()),
        program: Some("/bin/zsh".into()),
        args: vec!["-l".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
    };
    backend.spawn_session(spawn_config.clone())?;
    assert_eq!(
        backend.spawn_session(spawn_config),
        Err(CoreError::DuplicateSession(session_id))
    );

    backend.write_input(session_id, b"echo hi\n")?;
    assert_eq!(backend.written_input(session_id), Some(&b"echo hi\n"[..]));

    let resized = TerminalSize::new(120, 40, 8, 16)?;
    backend.resize_session(session_id, resized)?;
    assert_eq!(backend.recorded_size(session_id), Some(resized));

    backend.push_output(session_id, b"hi\r\n".to_vec())?;
    backend.push_exit(session_id, Some(0))?;
    assert_eq!(
        backend.poll_events(),
        vec![
            SessionOutputEvent::Output {
                session_id,
                bytes: b"hi\r\n".to_vec(),
            },
            SessionOutputEvent::Exited {
                session_id,
                exit_code: Some(0),
            },
        ]
    );
    assert!(backend.poll_events().is_empty());

    backend.close_session(session_id)?;
    assert_eq!(
        backend.write_input(session_id, b"after close"),
        Err(CoreError::UnknownSession(session_id))
    );
    Ok(())
}
