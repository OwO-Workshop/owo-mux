#![cfg(feature = "sim")]

use owo_mux_core::{
    CockpitRuntime, CoreError, Host, HostId, KITTY_FLAG_DISAMBIGUATE, KITTY_FLAG_REPORT_EVENTS,
    KeyModifiers, SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig,
    SimSessionBackend, SimTerminalBackend, TerminalBackend, TerminalEvent, TerminalKeyAction,
    TerminalKeyEvent, TerminalKeyInput, TerminalScroll, TerminalSize, TerminalSnapshot,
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
        host_id: HostId::new("local"),
        title: Some("zsh".into()),
        program: Some("/bin/zsh".into()),
        args: vec!["-l".into()],
        working_directory: Some("/tmp".into()),
        initial_size,
        extra_env: Default::default(),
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

#[test]
fn sim_terminal_backend_default_key_paste_focus_and_kitty_ports() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    assert_eq!(terminal.kitty_keyboard_flags()?, 0);
    assert_eq!(terminal.encode_focus_event(true)?, None);
    assert_eq!(terminal.encode_paste("a\nb")?, b"a\rb".to_vec());

    terminal.feed_bytes(b"\x1b[?2004h\x1b[?1004h\x1b[>3u")?;
    assert_eq!(
        terminal.kitty_keyboard_flags()?,
        KITTY_FLAG_DISAMBIGUATE | KITTY_FLAG_REPORT_EVENTS
    );
    assert_eq!(
        terminal.encode_paste("a\nb")?,
        b"\x1b[200~a\rb\x1b[201~".to_vec()
    );
    assert_eq!(terminal.encode_focus_event(true)?, Some(b"\x1b[I".to_vec()));
    assert_eq!(
        terminal.encode_focus_event(false)?,
        Some(b"\x1b[O".to_vec())
    );

    let shift_enter = TerminalKeyEvent::from_input(TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers {
            shift: true,
            ..KeyModifiers::default()
        },
    });
    assert_eq!(
        terminal.encode_key_event(&shift_enter, true)?,
        Some(b"\x1b[13;2u".to_vec())
    );
    assert_eq!(
        terminal.encode_key_event(
            &shift_enter.clone().with_action(TerminalKeyAction::Release),
            true
        )?,
        Some(b"\x1b[13;2:3u".to_vec())
    );

    terminal.feed_bytes(b"\x1b[<u")?;
    assert_eq!(terminal.kitty_keyboard_flags()?, 0);
    assert_eq!(
        terminal.encode_key_event(&shift_enter, true)?,
        Some(b"\n".to_vec())
    );
    assert_eq!(
        terminal.encode_key_event(&shift_enter.with_action(TerminalKeyAction::Release), true)?,
        None
    );
    Ok(())
}

struct CustomEncodingBackend {
    size: TerminalSize,
    alternate_screen: bool,
    focus_enabled: bool,
}

impl CustomEncodingBackend {
    fn new(size: TerminalSize) -> Result<Self, CoreError> {
        Ok(Self {
            size,
            alternate_screen: false,
            focus_enabled: true,
        })
    }
}

impl TerminalBackend for CustomEncodingBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        if bytes == b"ALT_ON" {
            self.alternate_screen = true;
        } else if bytes == b"FOCUS_OFF" {
            self.focus_enabled = false;
        }
        Ok(())
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
        self.size = size;
        Ok(())
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        Ok(TerminalSnapshot::blank(self.size.cols(), self.size.rows()))
    }

    fn scroll_viewport(&mut self, _scroll: TerminalScroll) -> Result<(), CoreError> {
        Ok(())
    }

    fn drain_events(&mut self) -> Vec<TerminalEvent> {
        Vec::new()
    }

    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
        Ok(self.focus_enabled)
    }

    fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        Ok(self.alternate_screen)
    }

    fn kitty_keyboard_flags(&self) -> Result<u8, CoreError> {
        Ok(KITTY_FLAG_DISAMBIGUATE | KITTY_FLAG_REPORT_EVENTS)
    }

    fn encode_key_event(
        &mut self,
        event: &TerminalKeyEvent,
        _option_as_alt: bool,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        if event.input.modifiers.platform || event.composing {
            return Ok(None);
        }
        Ok(Some(
            format!("KEY:{}:{:?}", event.input.key, event.action).into_bytes(),
        ))
    }

    fn encode_paste(&self, text: &str) -> Result<Vec<u8>, CoreError> {
        Ok(format!("PASTE:{text}").into_bytes())
    }

    fn encode_focus_event(&self, focused: bool) -> Result<Option<Vec<u8>>, CoreError> {
        if !self.focus_enabled {
            return Ok(None);
        }
        Ok(Some(if focused {
            b"FOCUS_IN".to_vec()
        } else {
            b"FOCUS_OUT".to_vec()
        }))
    }
}

#[test]
fn cockpit_runtime_delegates_key_paste_focus_and_preserves_primary_cmd_shortcuts()
-> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        size,
        CustomEncodingBackend::new,
    );
    let session_id = runtime.spawn_local_session("custom".into(), None)?;

    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(&b"FOCUS_IN"[..])
    );

    let key_a = TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    };
    assert_eq!(runtime.send_key_to_session(session_id, &key_a)?, 11);
    let release_a = TerminalKeyEvent::from_input(key_a).with_action(TerminalKeyAction::Release);
    assert_eq!(
        runtime.send_key_event_to_session(session_id, &release_a)?,
        13
    );

    let cmd_left = TerminalKeyInput {
        key: "left".into(),
        key_char: None,
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(runtime.send_key_to_session(session_id, &cmd_left)?, 1);
    let composing_cmd_left = TerminalKeyEvent::from_input(cmd_left.clone()).with_composing(true);
    assert_eq!(
        runtime.send_key_event_to_session(session_id, &composing_cmd_left)?,
        0
    );

    assert_eq!(runtime.send_paste_to_session(session_id, "hi")?, 8);

    runtime.set_window_focused(false)?;

    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(&b"FOCUS_INKEY:a:PressKEY:a:Release\x01PASTE:hiFOCUS_OUT"[..])
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"ALT_ON".to_vec())?;
    runtime.pump_events_at(100)?;
    assert_eq!(runtime.send_key_to_session(session_id, &cmd_left)?, 0);
    Ok(())
}
