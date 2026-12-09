#![cfg(feature = "sim")]

use owo_mux_core::{
    CockpitRuntime, CoreError, DetectedAgentKind, Host, HostId, KeyModifiers,
    MAX_SESSION_TITLE_CHARS, SessionBackend, SessionId, SessionProcessLiveness, SessionStatus,
    SimSessionBackend, SimTerminalBackend, TerminalKeyInput, TerminalSize,
    WORKING_DIRECTORY_POLL_INTERVAL_MS, compute_redraw_bounce_size,
    normalize_terminal_session_title,
};

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    ))
}

#[test]
fn runtime_spawns_routes_output_syncs_osc_title_updates_pwd_forwards_input_and_handles_exit()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    assert!(!runtime.send_key_to_active(&TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    })?);
    assert!(!runtime.send_paste_to_active("noop")?);

    let session_id = runtime.spawn_local_session("zsh".into(), Some("/tmp".into()))?;

    runtime.send_key_to_active(&TerminalKeyInput {
        key: "l".into(),
        key_char: Some("l".into()),
        modifiers: KeyModifiers::default(),
    })?;
    runtime.send_paste_to_active("s\n")?;
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(&b"ls\r"[..])
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x07\x1b]0;claude-code\x07\x1b]2;codex\x1b\\\x1b]7;file://local/home/user\x07ready"
            .to_vec(),
    )?;
    let changed = runtime.pump_events()?;
    assert!(changed);
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("codex")
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/home/user")
    );
    assert_eq!(runtime.active_visible_text()?.as_deref(), Some("ready"));

    runtime
        .session_backend_mut()
        .push_exit(session_id, Some(0))?;
    runtime.pump_events()?;
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    Ok(())
}

fn session_title(runtime: &SimRuntime, session_id: SessionId) -> Option<String> {
    runtime
        .controller()
        .session(session_id)
        .map(|s| s.title.clone())
}

fn session_user_named(runtime: &SimRuntime, session_id: SessionId) -> Option<bool> {
    runtime
        .controller()
        .session(session_id)
        .map(|s| s.user_named)
}

#[test]
fn runtime_rename_session_pins_title_against_osc_and_blank_rename_returns_to_auto_naming()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;
    assert_eq!(session_user_named(&runtime, session_id), Some(false));

    runtime.rename_session(session_id, "  My Build Agent  ".into())?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("My Build Agent")
    );
    assert_eq!(session_user_named(&runtime, session_id), Some(true));

    let missing_id = SessionId::new(999);
    assert_eq!(
        runtime.rename_session(missing_id, "Ghost".into()),
        Err(CoreError::UnknownSession(missing_id))
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]0;agy\x07\x1b]2;claude\x1b\\done".to_vec(),
    )?;
    runtime.pump_events()?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("My Build Agent")
    );

    runtime.rename_session(session_id, "   \t ".into())?;
    assert_eq!(session_user_named(&runtime, session_id), Some(false));
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("My Build Agent")
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]2;codex\x07".to_vec())?;
    runtime.pump_events()?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("codex")
    );
    Ok(())
}

#[test]
fn runtime_background_bell_sets_attention_and_typing_resets_to_running() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let s2 = runtime.spawn_local_session("two".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(s2));

    runtime
        .session_backend_mut()
        .push_output(s1, b"\x07".to_vec())?;
    runtime.pump_events()?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(runtime.controller().unread_attention_count(), 1);

    assert_eq!(runtime.focus_next_attention_session(), Some(s1));
    runtime.send_key_to_active(&TerminalKeyInput {
        key: "enter".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    })?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    Ok(())
}

#[test]
fn runtime_spawn_failure_rolls_back_focus_and_session_state_atomically() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let _s2 = runtime.spawn_local_session("two".into(), None)?;
    runtime.focus_session(s1)?;

    runtime
        .session_backend_mut()
        .fail_next_spawn("pty limit reached");
    let err = runtime.spawn_local_session("three".into(), None);
    assert_eq!(
        err,
        Err(CoreError::backend("sim spawn", "pty limit reached"))
    );
    assert_eq!(runtime.controller().sessions().len(), 2);
    assert_eq!(runtime.controller().buddies().len(), 2);
    assert_eq!(runtime.controller().active_session_id(), Some(s1));
    Ok(())
}

#[test]
fn runtime_surfaces_backend_error_without_dropping_other_sessions_in_batch() -> Result<(), CoreError>
{
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let s2 = runtime.spawn_local_session("two".into(), None)?;

    runtime
        .session_backend_mut()
        .push_error(s1, "pty read failed")?;
    runtime
        .session_backend_mut()
        .push_output(s2, b"still-alive".to_vec())?;

    let err = runtime.pump_events();
    assert_eq!(
        err,
        Err(CoreError::backend(
            format!("session {s1}"),
            "pty read failed"
        ))
    );
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.status),
        Some(SessionStatus::Error)
    );
    assert_eq!(
        runtime.active_visible_text()?.as_deref(),
        Some("still-alive")
    );
    Ok(())
}

#[test]
fn runtime_nonzero_exit_marks_error_and_resize_updates_all_live_sessions() -> Result<(), CoreError>
{
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let s2 = runtime.spawn_local_session("two".into(), None)?;

    let new_size = TerminalSize::new(100, 30, 8, 16)?;
    runtime.resize_viewport(new_size)?;
    assert_eq!(runtime.session_backend().recorded_size(s1), Some(new_size));
    assert_eq!(runtime.session_backend().recorded_size(s2), Some(new_size));

    runtime.session_backend_mut().push_exit(s2, Some(1))?;
    runtime.pump_events()?;
    assert_eq!(
        runtime.controller().session(s2).map(|s| s.status),
        Some(SessionStatus::Error)
    );

    runtime.close_session(s2)?;
    assert_eq!(runtime.controller().active_session_id(), Some(s1));
    assert_eq!(runtime.controller().sessions().len(), 1);
    assert_eq!(
        runtime.close_session(s2),
        Err(CoreError::UnknownSession(s2))
    );
    Ok(())
}

#[test]
fn runtime_polls_working_directory_on_interval_for_local_and_adopted_sessions_and_supports_immediate_refresh()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let remote_host_id = HostId::new("devbox");
    runtime.register_host(Host::remote_ssh(
        remote_host_id.clone(),
        "Dev Box",
        "devbox",
    ))?;

    let local_id = runtime.spawn_local_session("zsh".into(), None)?;
    let adopted_id = runtime.adopt_session(
        &remote_host_id,
        "devbox:0".into(),
        Some("file://devbox.local/workspace/".into()),
    )?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace")
    );
    let viewport_size = runtime.viewport_size();
    // Re-register adopted session in the sim backend so sim can report its polled cwd.
    runtime
        .session_backend_mut()
        .spawn_session(owo_mux_core::SessionSpawnConfig {
            session_id: adopted_id,
            host_id: remote_host_id,
            title: None,
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: viewport_size,
        })?;

    runtime
        .session_backend_mut()
        .set_working_directory(local_id, Some("/workspace/owo-mux/".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/workspace/blog".into()))?;

    assert!(runtime.pump_events_at(100)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/owo-mux")
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/blog")
    );

    runtime
        .session_backend_mut()
        .set_working_directory(local_id, Some("/workspace/other-repo".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/workspace/health".into()))?;
    assert!(!runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS - 1)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/owo-mux")
    );

    assert!(runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/other-repo")
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/health")
    );

    runtime.focus_session(local_id)?;
    runtime.session_backend_mut().push_output(
        local_id,
        b"\x1b]7;file://nested/opt/remote-dir\x07".to_vec(),
    )?;
    assert!(runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS * 2)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/opt/remote-dir")
    );
    assert!(!runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS * 3)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/opt/remote-dir")
    );
    assert!(runtime.refresh_active_session_working_directory()?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/other-repo")
    );

    runtime.focus_session(adopted_id)?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/workspace/snake".into()))?;
    assert!(runtime.refresh_active_session_working_directory()?);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace/snake")
    );
    assert!(!runtime.refresh_active_session_working_directory()?);
    Ok(())
}

#[test]
fn runtime_exposes_configured_local_host_id_and_forwards_spawn_title() -> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let devbox_id = HostId::new("devbox");
    let mut runtime = CockpitRuntime::new(
        Host::local(devbox_id.clone(), "Dev Box"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );

    assert_eq!(runtime.local_host_id(), &devbox_id);

    let session_id = runtime.spawn_session(
        &devbox_id,
        "agy-work".into(),
        Some("/bin/zsh".into()),
        vec!["-lic".into(), "agy; exec zsh -l".into()],
        Some("~/Office".into()),
    )?;
    assert_eq!(
        runtime.session_backend().recorded_title(session_id),
        Some("agy-work")
    );
    Ok(())
}

#[test]
fn runtime_sends_keys_and_reads_visible_text_for_specific_sessions() -> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );

    let first = runtime.spawn_local_session("first".into(), None)?;
    let second = runtime.spawn_local_session("second".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(second));

    runtime
        .session_backend_mut()
        .push_output(first, b"\x1b[?1hfirst-screen\r\nline-2".to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(second, b"second-screen".to_vec())?;
    assert!(runtime.pump_events_at(100)?);

    assert_eq!(runtime.session_visible_text(first)?, "first-screen\nline-2");
    assert_eq!(runtime.session_visible_text(second)?, "second-screen");
    assert_eq!(runtime.session_terminal_size(first)?, initial_size);
    assert_eq!(
        runtime.session_visible_text(SessionId::new(999)),
        Err(CoreError::UnknownSession(SessionId::new(999)))
    );

    let up_key = TerminalKeyInput {
        key: "up".into(),
        key_char: None,
        modifiers: KeyModifiers::default(),
    };
    let sent_first = runtime.send_key_to_session(first, &up_key)?;
    let sent_second = runtime.send_key_to_session(second, &up_key)?;
    assert_eq!(sent_first, 3);
    assert_eq!(sent_second, 3);
    assert_eq!(
        runtime.session_backend().written_input(first),
        Some(&b"\x1bOA"[..])
    );
    assert_eq!(
        runtime.session_backend().written_input(second),
        Some(&b"\x1b[A"[..])
    );
    assert_eq!(
        runtime.send_key_to_session(SessionId::new(999), &up_key),
        Err(CoreError::UnknownSession(SessionId::new(999)))
    );
    let (webview, _) = runtime.open_webview_session(owo_mux_core::OwOUiWebViewTarget::new(
        owo_mux_core::OwOUiSurface::Mux,
        None,
    )?)?;
    assert_eq!(runtime.send_key_to_session(webview, &up_key), Ok(0));
    assert_eq!(runtime.send_paste_to_session(webview, "hi"), Ok(0));
    assert_eq!(runtime.session_backend().written_input(webview), None);

    let (built_in, created) =
        runtime.open_built_in_webview_session(owo_mux_core::MuxBuiltInSurface::Kanban)?;
    assert!(created);
    assert_eq!(
        runtime.open_built_in_webview_session(owo_mux_core::MuxBuiltInSurface::Kanban)?,
        (built_in, false)
    );
    assert_eq!(runtime.send_key_to_session(built_in, &up_key), Ok(0));
    assert_eq!(runtime.send_paste_to_session(built_in, "hi"), Ok(0));
    assert_eq!(runtime.session_backend().written_input(built_in), None);
    Ok(())
}

#[test]
fn dropped_path_paste_targets_captured_session_across_session_switches_and_handles_closed_session()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );
    let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");
    runtime.register_host(remote_host)?;

    let target_session = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-agent".into(),
        None,
        Vec::new(),
        None,
    )?;
    let other_session = runtime.spawn_local_session("local-shell".into(), None)?;
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(other_session)
    );

    let payload = "/workspace/.tmp/owo-mux-drops/d1/spec.md";
    runtime.send_paste_to_session(target_session, payload)?;

    assert_eq!(
        runtime.session_backend().written_input(target_session),
        Some(payload.as_bytes())
    );
    assert_eq!(
        runtime.session_backend().written_input(other_session),
        Some(&[][..])
    );

    runtime.close_session(target_session)?;
    let after_close = runtime.send_paste_to_session(target_session, payload);
    assert_eq!(after_close, Err(CoreError::UnknownSession(target_session)));
    assert_eq!(
        runtime.session_backend().written_input(other_session),
        Some(&[][..])
    );
    Ok(())
}

#[test]
fn pump_events_detailed_separates_active_terminal_dirty_from_background_and_chrome_updates()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );

    let background = runtime.spawn_local_session("bg".into(), None)?;
    let active = runtime.spawn_local_session("active".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(active));

    let _ = runtime.pump_events_detailed_at(100)?;

    runtime
        .session_backend_mut()
        .push_output(background, b"streaming build log line\r\n".to_vec())?;
    let bg_plain = runtime.pump_events_detailed_at(150)?;
    assert!(!bg_plain.active_terminal_dirty);
    assert!(!bg_plain.chrome_dirty);
    assert!(bg_plain.background_output);
    assert!(!bg_plain.needs_ui_repaint());

    runtime
        .session_backend_mut()
        .push_output(background, b"\x07".to_vec())?;
    let bg_bell = runtime.pump_events_detailed_at(200)?;
    assert!(!bg_bell.active_terminal_dirty);
    assert!(bg_bell.chrome_dirty);
    assert!(bg_bell.needs_ui_repaint());

    runtime
        .session_backend_mut()
        .push_output(active, b"hello active\r\n".to_vec())?;
    let active_out = runtime.pump_events_detailed_at(250)?;
    assert!(active_out.active_terminal_dirty);
    assert!(!active_out.background_output);
    assert!(active_out.needs_ui_repaint());

    let idle = runtime.pump_events_detailed_at(260)?;
    assert!(!idle.active_terminal_dirty);
    assert!(!idle.chrome_dirty);
    assert!(!idle.background_output);
    assert!(!idle.needs_ui_repaint());
    Ok(())
}

#[test]
fn pump_events_coalesces_consecutive_output_chunks_reconciles_focus_once_and_computes_deadlines()
-> Result<(), CoreError> {
    use std::cell::Cell;
    use std::rc::Rc;

    struct CountingTerminal {
        inner: owo_mux_core::SimTerminalBackend,
        feed_calls: Rc<Cell<usize>>,
        focus_checks: Rc<Cell<usize>>,
    }

    impl owo_mux_core::TerminalBackend for CountingTerminal {
        fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
            self.feed_calls.set(self.feed_calls.get() + 1);
            self.inner.feed_bytes(bytes)
        }

        fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
            self.inner.resize(size)
        }

        fn size(&self) -> TerminalSize {
            self.inner.size()
        }

        fn snapshot(&mut self) -> Result<owo_mux_core::TerminalSnapshot, CoreError> {
            self.inner.snapshot()
        }

        fn visible_text(&mut self) -> Result<String, CoreError> {
            self.inner.visible_text()
        }

        fn drain_events(&mut self) -> Vec<owo_mux_core::TerminalEvent> {
            self.inner.drain_events()
        }

        fn scroll_viewport(
            &mut self,
            scroll: owo_mux_core::TerminalScroll,
        ) -> Result<(), CoreError> {
            self.inner.scroll_viewport(scroll)
        }

        fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
            self.inner.bracketed_paste_enabled()
        }

        fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
            self.inner.application_cursor_keys_enabled()
        }

        fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
            self.focus_checks.set(self.focus_checks.get() + 1);
            self.inner.focus_reporting_enabled()
        }
    }

    thread_local! {
        static FEED_CALLS: Rc<Cell<usize>> = Rc::new(Cell::new(0));
        static FOCUS_CHECKS: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    }

    fn build_counting_terminal(size: TerminalSize) -> Result<CountingTerminal, CoreError> {
        let feed_calls = FEED_CALLS.with(Rc::clone);
        let focus_checks = FOCUS_CHECKS.with(Rc::clone);
        Ok(CountingTerminal {
            inner: owo_mux_core::SimTerminalBackend::new(size),
            feed_calls,
            focus_checks,
        })
    }

    struct SpySessionBackend {
        inner: SimSessionBackend,
        last_prioritized_active: Option<SessionId>,
        last_prioritized_secondary: Option<SessionId>,
        last_osc7_notified: Option<(SessionId, String, u64)>,
        metadata_dirty: bool,
    }

    impl owo_mux_core::SessionBackend for SpySessionBackend {
        fn spawn_session(
            &mut self,
            config: owo_mux_core::SessionSpawnConfig,
        ) -> Result<(), CoreError> {
            self.inner.spawn_session(config)
        }

        fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
            self.inner.write_input(session_id, bytes)
        }

        fn resize_session(
            &mut self,
            session_id: SessionId,
            size: TerminalSize,
        ) -> Result<(), CoreError> {
            self.inner.resize_session(session_id, size)
        }

        fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
            self.inner.close_session(session_id)
        }

        fn poll_events(&mut self) -> Vec<owo_mux_core::SessionOutputEvent> {
            self.inner.poll_events()
        }

        fn poll_events_prioritized(
            &mut self,
            active_session: Option<SessionId>,
        ) -> Vec<owo_mux_core::SessionOutputEvent> {
            self.last_prioritized_active = active_session;
            self.last_prioritized_secondary = None;
            self.inner.poll_events()
        }

        fn poll_events_prioritized_with_secondary(
            &mut self,
            active_session: Option<SessionId>,
            secondary_active_session: Option<SessionId>,
        ) -> Vec<owo_mux_core::SessionOutputEvent> {
            self.last_prioritized_active = active_session;
            self.last_prioritized_secondary = secondary_active_session;
            self.inner.poll_events()
        }

        fn notify_osc7_working_directory(
            &mut self,
            session_id: SessionId,
            working_directory: &str,
            now_ms: u64,
        ) {
            self.last_osc7_notified = Some((session_id, working_directory.to_string(), now_ms));
        }

        fn take_metadata_dirty(&mut self) -> bool {
            std::mem::replace(&mut self.metadata_dirty, false)
        }

        fn session_liveness(
            &self,
            session_id: SessionId,
        ) -> Option<owo_mux_core::SessionProcessLiveness> {
            self.inner.session_liveness(session_id)
        }

        fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
            self.inner.session_working_directory(session_id)
        }
    }

    FEED_CALLS.with(|c| c.set(0));
    FOCUS_CHECKS.with(|c| c.set(0));

    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SpySessionBackend {
            inner: SimSessionBackend::new(),
            last_prioritized_active: None,
            last_prioritized_secondary: None,
            last_osc7_notified: None,
            metadata_dirty: false,
        },
        initial_size,
        build_counting_terminal,
    );

    let session_id = runtime.spawn_local_session("burst".into(), None)?;
    assert_eq!(runtime.next_timer_deadline_ms(0), None);

    FEED_CALLS.with(|c| c.set(0));
    FOCUS_CHECKS.with(|c| c.set(0));

    runtime.session_backend_mut().inner.set_liveness(
        session_id,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;

    for idx in 0..5 {
        runtime
            .session_backend_mut()
            .inner
            .push_output(session_id, format!("chunk-{idx} ").into_bytes())?;
    }
    runtime.session_backend_mut().inner.push_output(
        session_id,
        b"\x1b]7;file://local/workspace/owo-mux\x07".to_vec(),
    )?;

    assert!(runtime.pump_events_at(1_000)?);
    assert_eq!(
        runtime.session_backend().last_prioritized_active,
        Some(session_id)
    );
    assert_eq!(runtime.session_backend().last_prioritized_secondary, None);
    assert_eq!(
        runtime.session_backend().last_osc7_notified,
        Some((session_id, "/workspace/owo-mux".to_string(), 1_000))
    );
    assert_eq!(FEED_CALLS.with(|c| c.get()), 1);
    assert_eq!(FOCUS_CHECKS.with(|c| c.get()), 1);
    assert!(
        runtime
            .session_visible_text(session_id)?
            .contains("chunk-0 chunk-1 chunk-2 chunk-3 chunk-4")
    );

    assert!(runtime.next_timer_deadline_ms(1_000).is_some());

    runtime.session_backend_mut().inner.set_liveness(
        session_id,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime.session_backend_mut().metadata_dirty = true;
    assert!(runtime.pump_events_at(1_050)?);
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(owo_mux_core::SessionStatus::Stopped)
    );
    assert_eq!(runtime.next_timer_deadline_ms(1_050), None);

    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    runtime.set_session_helper(helper_id, true)?;
    runtime.focus_session(session_id)?;
    runtime.set_helper_prioritized(true);
    let _ = runtime.pump_events_at(1_100)?;
    assert_eq!(
        runtime.session_backend().last_prioritized_active,
        Some(session_id)
    );
    assert_eq!(
        runtime.session_backend().last_prioritized_secondary,
        Some(helper_id)
    );

    runtime.set_helper_prioritized(false);
    let _ = runtime.pump_events_at(1_150)?;
    assert_eq!(runtime.session_backend().last_prioritized_secondary, None);
    Ok(())
}

#[test]
fn set_timestamp_ms_anchors_user_input_and_scrolled_up_telemetry_skips_timer_deadline()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("Main".into(), None)?;
    let _ = runtime.pump_events_at(1_000)?;

    runtime.set_timestamp_ms(20_000);
    runtime.send_raw_input(session_id, b"cargo test\r")?;
    let deadline_after_enter = runtime.next_timer_deadline_ms(20_000);
    assert!(
        deadline_after_enter.is_some_and(|deadline| deadline > 20_000),
        "expected Enter debounce deadline anchored at set_timestamp_ms(20_000), got {deadline_after_enter:?}"
    );

    let enter_grace_done_ms = 20_000 + owo_mux_core::POST_ENTER_GRACE_MS;
    let _ = runtime.pump_events_at(enter_grace_done_ms)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    let liveness_ms = enter_grace_done_ms + 5_000;
    let _ = runtime.pump_events_at(liveness_ms)?;
    runtime.scroll_active_viewport(owo_mux_core::TerminalScroll::Delta(-5))?;
    runtime
        .session_backend_mut()
        .push_output(session_id, b"streaming footer line\r\n".to_vec())?;
    let _ = runtime.pump_events_at(liveness_ms + 100)?;
    let settled_ms = liveness_ms + 100 + owo_mux_core::SILENCE_DEBOUNCE_MS + 1_000;
    let _ = runtime.pump_events_at(settled_ms)?;
    assert_eq!(
        runtime.next_timer_deadline_ms(settled_ms),
        None,
        "scrolled-up dirty telemetry must not keep re-arming timer deadlines"
    );

    runtime.scroll_active_viewport(owo_mux_core::TerminalScroll::Bottom)?;
    assert!(
        runtime.next_timer_deadline_ms(settled_ms).is_some(),
        "scrolling back to bottom must re-enable the pending dirty footer telemetry deadline"
    );
    Ok(())
}

#[test]
fn runtime_reorder_session_updates_display_and_cycle_order() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("Alpha".into(), None)?;
    let s2 = runtime.spawn_local_session("Beta".into(), None)?;
    let s3 = runtime.spawn_local_session("Gamma".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(s3));

    assert!(runtime.reorder_session(s3, 0)?);
    assert!(!runtime.reorder_session(s3, 0)?);
    assert_eq!(
        runtime
            .controller()
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s3, s1, s2]
    );
    assert_eq!(runtime.focus_next_session(), Some(s1));
    assert_eq!(runtime.focus_next_session(), Some(s2));
    assert_eq!(runtime.focus_previous_session(), Some(s1));

    let missing = SessionId::new(777);
    assert_eq!(
        runtime.reorder_session(missing, 1),
        Err(CoreError::UnknownSession(missing))
    );
    Ok(())
}

#[test]
fn runtime_reorder_folder_updates_display_order_and_rejects_unknown_folder() -> Result<(), CoreError>
{
    let mut runtime = build_sim_runtime()?;
    let f1 = runtime.create_folder("Backend")?;
    let f2 = runtime.create_folder("Frontend")?;
    let f3 = runtime.create_folder("Infra")?;

    assert!(runtime.reorder_folder(&f3.id, 0)?);
    assert!(!runtime.reorder_folder(&f3.id, 0)?);
    assert_eq!(
        runtime
            .controller()
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f3.id.as_str(), f1.id.as_str(), f2.id.as_str()]
    );

    assert!(runtime.reorder_folder(&f3.id, 99)?);
    assert_eq!(
        runtime
            .controller()
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f1.id.as_str(), f2.id.as_str(), f3.id.as_str()]
    );

    assert_eq!(
        runtime.reorder_folder("folder-missing", 0),
        Err(CoreError::UnknownFolder("folder-missing".into()))
    );
    Ok(())
}

#[test]
fn compute_redraw_bounce_size_handles_standard_and_ultra_narrow_terminals_safely()
-> Result<(), CoreError> {
    let standard = TerminalSize::new(100, 32, 8, 19)?;
    let standard_bounce = compute_redraw_bounce_size(standard);
    assert_eq!(standard_bounce, Some(TerminalSize::new(99, 32, 8, 19)?));

    let min_col_bounce = TerminalSize::new(3, 24, 8, 19)?;
    assert_eq!(
        compute_redraw_bounce_size(min_col_bounce),
        Some(TerminalSize::new(2, 24, 8, 19)?)
    );

    let narrow_tall = TerminalSize::new(2, 24, 8, 19)?;
    assert_eq!(
        compute_redraw_bounce_size(narrow_tall),
        Some(TerminalSize::new(2, 23, 8, 19)?)
    );

    let one_col_tall = TerminalSize::new(1, 3, 8, 19)?;
    assert_eq!(
        compute_redraw_bounce_size(one_col_tall),
        Some(TerminalSize::new(1, 2, 8, 19)?)
    );

    let tiny_2x2 = TerminalSize::new(2, 2, 8, 19)?;
    assert_eq!(compute_redraw_bounce_size(tiny_2x2), None);

    let tiny_1x1 = TerminalSize::new(1, 1, 8, 19)?;
    assert_eq!(compute_redraw_bounce_size(tiny_1x1), None);
    Ok(())
}

#[test]
fn hard_redraw_active_session_bounces_resize_restores_exact_size_and_refreshes_metadata()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    assert!(!runtime.hard_redraw_active_session()?);
    assert_eq!(runtime.session_backend().metadata_refresh_count(), 1);

    let session_id = runtime.spawn_local_session("Claude".into(), Some("/repo".into()))?;
    let expected_size = runtime.viewport_size();
    let expected_bounce = compute_redraw_bounce_size(expected_size);
    assert!(expected_bounce.is_some());

    assert!(runtime.hard_redraw_active_session()?);
    assert_eq!(runtime.session_backend().metadata_refresh_count(), 2);
    assert_eq!(runtime.session_backend().redraw_count(session_id), Some(1));
    assert_eq!(
        runtime.session_backend().recorded_size(session_id),
        Some(expected_size)
    );
    assert_eq!(
        runtime.session_backend().resize_history(session_id),
        Some(
            expected_bounce
                .into_iter()
                .chain(std::iter::once(expected_size))
                .collect::<Vec<_>>()
                .as_slice()
        )
    );
    assert_eq!(runtime.viewport_size(), expected_size);

    let tiny_size = TerminalSize::new(2, 2, 8, 19)?;
    runtime.resize_viewport(tiny_size)?;
    assert!(runtime.hard_redraw_active_session()?);
    assert_eq!(
        runtime.session_backend().recorded_size(session_id),
        Some(tiny_size)
    );
    assert_eq!(runtime.session_backend().redraw_count(session_id), Some(2));

    let unknown_id = SessionId::new(9_999);
    assert_eq!(
        runtime
            .session_backend_mut()
            .force_redraw_session(unknown_id, expected_size),
        Err(CoreError::UnknownSession(unknown_id))
    );

    runtime
        .session_backend_mut()
        .set_working_directory(session_id, Some("/repo-updated".into()))?;
    runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/repo-updated")
    );
    runtime
        .session_backend_mut()
        .set_working_directory(session_id, Some("/repo-fresh".into()))?;
    assert!(runtime.hard_redraw_active_session()?);
    runtime.pump_events_at(1_050)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/repo-fresh")
    );
    assert!(!runtime.has_pending_cursor_move());

    runtime
        .session_backend_mut()
        .push_exit(session_id, Some(0))?;
    runtime.pump_events()?;
    assert!(!runtime.hard_redraw_active_session()?);
    assert_eq!(runtime.session_backend().redraw_count(session_id), Some(3));
    assert_eq!(runtime.session_backend().metadata_refresh_count(), 5);
    Ok(())
}

#[test]
fn runtime_keeps_session_running_during_active_subagents_and_viewport_work_indicators()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let agent_subagents = runtime.spawn_local_session("claude-subagents".into(), None)?;
    let agent_thinking = runtime.spawn_local_session("codex-thinking".into(), None)?;
    let _focused = runtime.spawn_local_session("focused-shell".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        agent_subagents,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime.session_backend_mut().set_liveness(
        agent_thinking,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;

    runtime.session_backend_mut().push_output(
        agent_subagents,
        b"opus 4.6 \xe2\x94\x82 ctx 27% \xe2\x94\x82 2 subagents\r\n".to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        agent_thinking,
        b"\xe2\xa0\x8b Thinking\xe2\x80\xa6 (esc to interrupt)\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;

    let after_long_silence = 1_000 + owo_mux_core::SILENCE_DEBOUNCE_MS + 60_000;
    runtime.pump_events_at(after_long_silence)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_subagents)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );
    assert_eq!(
        runtime
            .controller()
            .session(agent_thinking)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime
        .session_backend_mut()
        .push_output(agent_subagents, b"\x07".to_vec())?;
    runtime.pump_events_at(after_long_silence + 1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_subagents)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime.session_backend_mut().push_output(
        agent_subagents,
        b"\x1b]7501;state=blocked:kind=permission\x07".to_vec(),
    )?;
    runtime.pump_events_at(after_long_silence + 2_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_subagents)
            .map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );

    runtime.session_backend_mut().push_output(
        agent_thinking,
        b"\x1b[2JDo you want to proceed?\r\nEnter to confirm \xc2\xb7 Esc to cancel\r\n".to_vec(),
    )?;
    let prompt_at = after_long_silence + 3_000;
    runtime.pump_events_at(prompt_at)?;
    runtime.pump_events_at(prompt_at + owo_mux_core::TELEMETRY_POLL_INTERVAL_MS)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_thinking)
            .map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    let after_prompt_silence =
        prompt_at + owo_mux_core::TELEMETRY_POLL_INTERVAL_MS + owo_mux_core::SILENCE_DEBOUNCE_MS;
    runtime.pump_events_at(after_prompt_silence)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_thinking)
            .map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );

    runtime
        .session_backend_mut()
        .push_output(agent_thinking, b"\x1b[2Jok!\r\n".to_vec())?;
    runtime.pump_events_at(after_prompt_silence + 1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_thinking)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime.session_backend_mut().set_liveness(
        agent_subagents,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime.pump_events_at(after_prompt_silence + 2_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_subagents)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    runtime.focus_session(agent_subagents)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_subagents)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    Ok(())
}

#[test]
fn runtime_osc7501_deferred_subagent_completion_survives_pty_output_and_foreground_exit()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let deferred_osc = runtime.spawn_local_session("osc-deferred".into(), None)?;
    let exit_deferred = runtime.spawn_local_session("exit-deferred".into(), None)?;
    let footer_agent = runtime.spawn_local_session("footer-subagents".into(), None)?;
    let _focused = runtime.spawn_local_session("focused".into(), None)?;

    for session_id in [deferred_osc, exit_deferred, footer_agent] {
        runtime.session_backend_mut().set_liveness(
            session_id,
            Some(owo_mux_core::SessionProcessLiveness {
                foreground_job_active: true,
            }),
        )?;
    }

    runtime.session_backend_mut().push_output(
        deferred_osc,
        b"\x1b]7501;state=working:subagents=2\x07".to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        exit_deferred,
        b"\x1b]7501;state=working:subagents=2\x07".to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        footer_agent,
        b"opus 4.6 \xe2\x94\x82 ctx 40% \xe2\x94\x82 2 subagents\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;

    runtime
        .session_backend_mut()
        .push_output(deferred_osc, b"\x1b]7501;state=done\x07".to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(exit_deferred, b"\x1b]7501;state=done\x07".to_vec())?;
    runtime.pump_events_at(2_000)?;
    assert_eq!(
        runtime.controller().session(deferred_osc).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    assert_eq!(
        runtime
            .controller()
            .session(exit_deferred)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime.session_backend_mut().push_output(
        deferred_osc,
        b"subagent-1 finished writing review report\r\n".to_vec(),
    )?;
    runtime.pump_events_at(3_000)?;
    assert_eq!(
        runtime.controller().session(deferred_osc).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime
        .session_backend_mut()
        .push_output(deferred_osc, b"\x1b]7501;subagents=0\x07".to_vec())?;
    runtime.pump_events_at(4_000)?;
    assert_eq!(
        runtime.controller().session(deferred_osc).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    runtime.session_backend_mut().push_output(
        deferred_osc,
        b"\x1b]7501;state=done:subagents=2\x07".to_vec(),
    )?;
    runtime.pump_events_at(5_000)?;
    assert_eq!(
        runtime.controller().session(deferred_osc).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    runtime
        .session_backend_mut()
        .push_output(deferred_osc, b"\x1b]7501;subagents=0\x07".to_vec())?;
    runtime.pump_events_at(6_000)?;
    assert_eq!(
        runtime.controller().session(deferred_osc).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    runtime.session_backend_mut().set_liveness(
        exit_deferred,
        Some(owo_mux_core::SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime.pump_events_at(7_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(exit_deferred)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    runtime
        .session_backend_mut()
        .push_output(footer_agent, b"\x1b[2J\xe2\x9d\xaf \r\n".to_vec())?;
    runtime.pump_events_at(8_000)?;
    let footer_cleared_at = 8_000 + owo_mux_core::TELEMETRY_POLL_INTERVAL_MS;
    runtime.pump_events_at(footer_cleared_at)?;
    assert_eq!(
        runtime.controller().session(footer_agent).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    runtime.pump_events_at(footer_cleared_at + owo_mux_core::IDLE_PROMPT_SETTLE_MS)?;
    assert_eq!(
        runtime.controller().session(footer_agent).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    Ok(())
}

#[test]
fn runtime_unregister_remote_host_detaches_sessions_without_killing_backend_panes()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let devbox_id = HostId::new("devbox");
    runtime.register_host(Host::remote_ssh(devbox_id.clone(), "Dev Box", "devbox"))?;

    let local_session = runtime.spawn_local_session("local".into(), None)?;
    let remote_session =
        runtime.spawn_session(&devbox_id, "remote".into(), None, Vec::new(), None)?;
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(remote_session)
    );

    assert!(matches!(
        runtime.unregister_remote_host(&HostId::new("local")),
        Err(CoreError::BackendFailure { context, .. }) if context == "unregister host"
    ));
    assert_eq!(
        runtime.unregister_remote_host(&HostId::new("missing")),
        Err(CoreError::UnknownHost(HostId::new("missing")))
    );

    let detached = runtime.unregister_remote_host(&devbox_id)?;
    assert_eq!(detached, vec![remote_session]);
    assert_eq!(runtime.controller().hosts().len(), 1);
    assert_eq!(runtime.controller().sessions().len(), 1);
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(local_session)
    );
    assert!(
        runtime
            .session_backend()
            .spawn_config(remote_session)
            .is_some()
    );
    Ok(())
}

#[test]
fn normalize_terminal_session_title_cleans_controls_spinners_truncates_and_rejects_blank() {
    assert_eq!(
        normalize_terminal_session_title("  Auth Refactor  ").as_deref(),
        Some("Auth Refactor")
    );
    assert_eq!(
        normalize_terminal_session_title("\x00\x07\x1bAuth\x7f Refactor\r\n").as_deref(),
        Some("Auth Refactor")
    );
    assert_eq!(
        normalize_terminal_session_title("Claude\tCode").as_deref(),
        Some("Claude Code")
    );
    assert_eq!(
        normalize_terminal_session_title("Auth\r\nRefactor").as_deref(),
        Some("Auth Refactor")
    );
    for spinner in ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'] {
        let framed = format!("  {spinner}  Auth Refactor  ");
        assert_eq!(
            normalize_terminal_session_title(&framed).as_deref(),
            Some("Auth Refactor")
        );
    }
    assert_eq!(
        normalize_terminal_session_title("⠋⠙  Auth Refactor").as_deref(),
        Some("Auth Refactor")
    );
    assert_eq!(
        normalize_terminal_session_title("✳ Claude Code").as_deref(),
        Some("Claude Code")
    );
    assert_eq!(normalize_terminal_session_title("✳  "), None);
    assert_eq!(
        normalize_terminal_session_title("✦ Antigravity").as_deref(),
        Some("✦ Antigravity")
    );

    assert_eq!(normalize_terminal_session_title(""), None);
    assert_eq!(normalize_terminal_session_title("   \t\r\n  "), None);
    assert_eq!(normalize_terminal_session_title("\x00\x07\x1b\x7f"), None);
    assert_eq!(normalize_terminal_session_title("⠋  "), None);
    assert_eq!(normalize_terminal_session_title("⠙⠹"), None);

    let exact_utf8 = "é".repeat(MAX_SESSION_TITLE_CHARS);
    assert_eq!(
        normalize_terminal_session_title(&exact_utf8).as_deref(),
        Some(exact_utf8.as_str())
    );
    let overlong_utf8 = "é".repeat(MAX_SESSION_TITLE_CHARS + 5);
    assert_eq!(
        normalize_terminal_session_title(&overlong_utf8).as_deref(),
        Some(exact_utf8.as_str())
    );
    let trailing_space_cut = format!("{}   overflow", "a".repeat(MAX_SESSION_TITLE_CHARS - 2));
    assert_eq!(
        normalize_terminal_session_title(&trailing_space_cut).as_deref(),
        Some("a".repeat(MAX_SESSION_TITLE_CHARS - 2).as_str())
    );
}

#[test]
fn runtime_osc_title_syncs_session_title_and_avoids_chrome_dirty_thrashing_on_spinner_frames()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]2;Auth Refactor\x07".to_vec())?;
    let renamed = runtime.pump_events_detailed_at(100)?;
    assert!(renamed.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Auth Refactor")
    );

    for (idx, spinner) in ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏']
        .into_iter()
        .enumerate()
    {
        let seq = format!("\x1b]2;{spinner} Auth Refactor\x07");
        runtime
            .session_backend_mut()
            .push_output(session_id, seq.into_bytes())?;
        let outcome = runtime.pump_events_detailed_at(200 + idx as u64 * 10)?;
        assert!(
            !outcome.chrome_dirty,
            "spinner frame {spinner} should not mark chrome_dirty"
        );
        assert_eq!(
            runtime
                .controller()
                .session(session_id)
                .map(|s| s.title.as_str()),
            Some("Auth Refactor")
        );
    }

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]0;Auth Refactor\x07".to_vec())?;
    let identical = runtime.pump_events_detailed_at(350)?;
    assert!(!identical.chrome_dirty);

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]2;\x07\x1b]2;   \x07\x1b]2;\xe2\xa0\xb9  \x07".to_vec(),
    )?;
    let blank = runtime.pump_events_detailed_at(400)?;
    assert!(!blank.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Auth Refactor")
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]0;Billing Fix\x07".to_vec())?;
    let updated = runtime.pump_events_detailed_at(450)?;
    assert!(updated.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Billing Fix")
    );
    Ok(())
}

#[test]
fn runtime_tmux_pane_title_syncs_and_filters_bare_hostnames_and_blank_titles()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let devbox_id = HostId::new("devbox");
    runtime.register_host(Host::remote_ssh(devbox_id.clone(), "Dev Box", "devbox"))?;

    let local_session = runtime.spawn_local_session("zsh".into(), None)?;
    let remote_session =
        runtime.spawn_session(&devbox_id, "devbox:shell".into(), None, Vec::new(), None)?;
    let idle_local_session = runtime.spawn_local_session("shell #2".into(), None)?;

    runtime
        .session_backend_mut()
        .set_pane_title(local_session, Some("Christians-Mac-mini.local".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(remote_session, Some("devbox".into()))?;
    runtime.session_backend_mut().set_liveness(
        idle_local_session,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_pane_title(idle_local_session, Some("constdealserrno".into()))?;

    let initial_poll = runtime.pump_events_detailed_at(500)?;
    assert!(!initial_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(local_session)
            .map(|s| s.title.as_str()),
        Some("zsh")
    );
    assert_eq!(
        runtime
            .controller()
            .session(remote_session)
            .map(|s| s.title.as_str()),
        Some("devbox:shell")
    );
    assert_eq!(
        runtime
            .controller()
            .session(idle_local_session)
            .map(|s| s.title.as_str()),
        Some("shell #2")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(remote_session, Some("   \x07\x1b ".into()))?;
    let blank_poll = runtime.pump_events_detailed_at(1_000)?;
    assert!(!blank_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(remote_session)
            .map(|s| s.title.as_str()),
        Some("devbox:shell")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(local_session, Some("⠋ Auth Refactor".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(remote_session, Some("✦ Antigravity".into()))?;
    let renamed_poll = runtime.pump_events_detailed_at(1_500)?;
    assert!(renamed_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(local_session)
            .map(|s| s.title.as_str()),
        Some("Auth Refactor")
    );
    assert_eq!(
        runtime
            .controller()
            .session(remote_session)
            .map(|s| s.title.as_str()),
        Some("✦ Antigravity")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(local_session, Some("⠙ Auth Refactor".into()))?;
    let spinner_poll = runtime.pump_events_detailed_at(2_000)?;
    assert!(!spinner_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(local_session)
            .map(|s| s.title.as_str()),
        Some("Auth Refactor")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(idle_local_session, Some("Deploy Box".into()))?;
    let idle_rename_poll = runtime.pump_events_detailed_at(2_500)?;
    assert!(idle_rename_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(idle_local_session)
            .map(|s| s.title.as_str()),
        Some("Deploy Box")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(remote_session, Some("devbox.internal".into()))?;
    let hostname_reset_poll = runtime.pump_events_detailed_at(3_000)?;
    assert!(!hostname_reset_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(remote_session)
            .map(|s| s.title.as_str()),
        Some("✦ Antigravity")
    );
    Ok(())
}

#[test]
fn runtime_manual_sidebar_rename_survives_spinner_and_every_later_osc_or_pane_title()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("⠋ Auth Refactor".into()))?;
    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]2;\xe2\xa0\x8b Auth Refactor\x07".to_vec(),
    )?;
    let first = runtime.pump_events_detailed_at(500)?;
    assert!(first.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Auth Refactor")
    );

    runtime.rename_session(session_id, "My Custom Tab".into())?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("My Custom Tab")
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]2;\xe2\xa0\x99 Auth Refactor\x07".to_vec(),
    )?;
    let spinner_after_manual = runtime.pump_events_detailed_at(1_000)?;
    assert!(!spinner_after_manual.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("My Custom Tab")
    );

    for (at_ms, raw) in [
        (1_100, b"\x1b]2;Stage One\x07".to_vec()),
        (1_700, b"\x1b]2;Payment Fix\x07".to_vec()),
    ] {
        runtime.session_backend_mut().push_output(session_id, raw)?;
        runtime.pump_events_detailed_at(at_ms)?;
        assert_eq!(
            session_title(&runtime, session_id).as_deref(),
            Some("My Custom Tab")
        );
    }

    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("Release Prep".into()))?;
    runtime.pump_events_detailed_at(2_300)?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("My Custom Tab")
    );

    runtime.rename_session(session_id, String::new())?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("Release Prep")
    );
    Ok(())
}

#[test]
fn runtime_manual_rename_before_first_poll_preserves_signal2_agent_and_blocks_spinner_clobber()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(session_id, Some("node".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("⠋ Claude Code".into()))?;

    runtime.rename_session(session_id, "Custom Claude Tab".into())?;

    let first_poll = runtime.pump_events_detailed_at(500)?;
    assert!(first_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Custom Claude Tab")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("⠙ Claude Code".into()))?;
    let spinner_poll = runtime.pump_events_detailed_at(1_000)?;
    assert!(!spinner_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Custom Claude Tab")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("Auth Refactor".into()))?;
    runtime.pump_events_detailed_at(1_500)?;
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("Custom Claude Tab")
    );
    Ok(())
}

#[test]
fn runtime_idle_to_active_transition_preserves_signal2_agent_detection_for_unchanged_pane_title()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_pane_title(session_id, Some("✳ Claude Code".into()))?;
    runtime.pump_events_detailed_at(500)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(session_id, Some("node".into()))?;
    let active_poll = runtime.pump_events_detailed_at(1_000)?;
    assert!(active_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );
    Ok(())
}

#[test]
fn runtime_seeded_persisted_session_preserves_title_on_restart_and_honors_later_rename()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let devbox_id = HostId::new("devbox");
    runtime.register_host(Host::remote_ssh(
        devbox_id.clone(),
        "Dev Box",
        "dev@devbox.example.com",
    ))?;
    let ip_host_id = HostId::new("tailscale-ip");
    runtime.register_host(Host::remote_ssh(
        ip_host_id.clone(),
        "Tailscale IP",
        "100.64.0.10",
    ))?;

    let adopted_id = runtime.adopt_session(&devbox_id, "Frontend Tab".into(), None)?;
    runtime
        .session_backend_mut()
        .spawn_session(owo_mux_core::SessionSpawnConfig {
            session_id: adopted_id,
            host_id: devbox_id.clone(),
            title: Some("Frontend Tab".into()),
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: TerminalSize::new(40, 10, 8, 16)?,
        })?;
    runtime.session_backend_mut().set_liveness(
        adopted_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(adopted_id, Some("node".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(adopted_id, Some("✳ Claude Code".into()))?;
    runtime.seed_terminal_title_baseline(adopted_id, "✳ Claude Code");

    let first_poll = runtime.pump_events_detailed_at(500)?;
    assert!(first_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.title.as_str()),
        Some("Frontend Tab")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(adopted_id, Some("⠋ ✳ Claude Code".into()))?;
    let spinner_poll = runtime.pump_events_detailed_at(1_000)?;
    assert!(!spinner_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.title.as_str()),
        Some("Frontend Tab")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(adopted_id, Some("devbox".into()))?;
    let fqdn_alias_poll = runtime.pump_events_detailed_at(1_500)?;
    assert!(!fqdn_alias_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.title.as_str()),
        Some("Frontend Tab")
    );

    runtime
        .session_backend_mut()
        .set_pane_title(adopted_id, Some("Checkout Flow".into()))?;
    let live_rename_poll = runtime.pump_events_detailed_at(2_000)?;
    assert!(live_rename_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.title.as_str()),
        Some("Checkout Flow")
    );

    let ip_session =
        runtime.spawn_session(&ip_host_id, "ip:shell".into(), None, Vec::new(), None)?;
    runtime
        .session_backend_mut()
        .set_pane_title(ip_session, Some("100".into()))?;
    let ip_label_poll = runtime.pump_events_detailed_at(2_500)?;
    assert!(ip_label_poll.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(ip_session)
            .map(|s| s.title.as_str()),
        Some("100")
    );
    Ok(())
}

#[test]
fn dirty_tracking_backend_skips_clean_idle_metadata_sweeps_and_reads_single_snapshot_when_dirty()
-> Result<(), CoreError> {
    use std::cell::Cell;

    struct DirtyTrackingBackend {
        inner: SimSessionBackend,
        dirty: bool,
        snapshot_calls: Cell<usize>,
        individual_calls: Cell<usize>,
    }

    impl SessionBackend for DirtyTrackingBackend {
        fn spawn_session(
            &mut self,
            config: owo_mux_core::SessionSpawnConfig,
        ) -> Result<(), CoreError> {
            self.inner.spawn_session(config)
        }

        fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
            self.inner.write_input(session_id, bytes)
        }

        fn resize_session(
            &mut self,
            session_id: SessionId,
            size: TerminalSize,
        ) -> Result<(), CoreError> {
            self.inner.resize_session(session_id, size)
        }

        fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
            self.inner.close_session(session_id)
        }

        fn poll_events(&mut self) -> Vec<owo_mux_core::SessionOutputEvent> {
            self.inner.poll_events()
        }

        fn tracks_metadata_dirty(&self) -> bool {
            true
        }

        fn take_metadata_dirty(&mut self) -> bool {
            std::mem::replace(&mut self.dirty, false)
        }

        fn session_metadata_snapshot(
            &self,
            session_id: SessionId,
        ) -> owo_mux_core::SessionMetadataSnapshot {
            self.snapshot_calls.set(self.snapshot_calls.get() + 1);
            owo_mux_core::SessionMetadataSnapshot {
                liveness: self.inner.session_liveness(session_id),
                working_directory: self.inner.session_working_directory(session_id),
                foreground_command: self.inner.session_foreground_command(session_id),
                pane_title: self.inner.session_pane_title(session_id),
            }
        }

        fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
            self.individual_calls.set(self.individual_calls.get() + 1);
            self.inner.session_liveness(session_id)
        }

        fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
            self.individual_calls.set(self.individual_calls.get() + 1);
            self.inner.session_working_directory(session_id)
        }

        fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
            self.individual_calls.set(self.individual_calls.get() + 1);
            self.inner.session_foreground_command(session_id)
        }

        fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
            self.individual_calls.set(self.individual_calls.get() + 1);
            self.inner.session_pane_title(session_id)
        }
    }

    let size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        DirtyTrackingBackend {
            inner: SimSessionBackend::new(),
            dirty: false,
            snapshot_calls: Cell::new(0),
            individual_calls: Cell::new(0),
        },
        size,
        build_sim_terminal,
    );
    let session_id = runtime.spawn_local_session("idle".into(), None)?;

    for step in 1..=10_u64 {
        let outcome = runtime.pump_events_detailed_at(step * 1_000)?;
        assert!(!outcome.chrome_dirty);
        assert!(!outcome.active_terminal_dirty);
    }
    assert_eq!(runtime.session_backend().snapshot_calls.get(), 0);
    assert_eq!(runtime.session_backend().individual_calls.get(), 0);

    runtime.session_backend_mut().inner.set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .inner
        .set_working_directory(session_id, Some("/workspace/app".into()))?;
    runtime
        .session_backend_mut()
        .inner
        .set_foreground_command(session_id, Some("claude".into()))?;
    runtime
        .session_backend_mut()
        .inner
        .set_pane_title(session_id, Some("Build Refactor".into()))?;
    runtime.session_backend_mut().dirty = true;

    let dirty_outcome = runtime.pump_events_detailed_at(11_000)?;
    assert!(dirty_outcome.chrome_dirty);
    assert_eq!(runtime.session_backend().snapshot_calls.get(), 1);
    assert_eq!(runtime.session_backend().individual_calls.get(), 0);
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    assert_eq!(session.working_directory.as_deref(), Some("/workspace/app"));
    assert_eq!(session.detected_agent, DetectedAgentKind::ClaudeCode);
    assert_eq!(session.title, "Build Refactor");

    for step in 12..=20_u64 {
        let idle_again = runtime.pump_events_detailed_at(step * 1_000)?;
        assert!(!idle_again.chrome_dirty);
    }
    assert_eq!(runtime.session_backend().snapshot_calls.get(), 1);
    assert_eq!(runtime.session_backend().individual_calls.get(), 0);

    runtime
        .session_backend_mut()
        .inner
        .push_output(session_id, b"\x1b]2;Live OSC Title\x07".to_vec())?;
    let osc_outcome = runtime.pump_events_detailed_at(21_000)?;
    assert!(osc_outcome.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("Live OSC Title")
    );
    assert_eq!(runtime.session_backend().snapshot_calls.get(), 1);
    Ok(())
}

#[test]
fn snapshot_all_session_recent_lines_captures_scrollback_and_viewport_for_every_session()
-> Result<(), CoreError> {
    let local_host = Host::local(HostId::new("local"), "Local");
    let size = TerminalSize::new(40, 4, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        build_sim_terminal,
    );

    let first_id = runtime.spawn_local_session("Build Session".into(), None)?;
    let second_id = runtime.spawn_local_session("Server Session".into(), None)?;

    runtime.session_backend_mut().push_output(
        first_id,
        b"scrollback-error-01\r\nscrollback-error-02\r\nscrollback-error-03\r\nviewport-line-04\r\nviewport-line-05\r\nviewport-line-06"
            .to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        second_id,
        b"listening on 127.0.0.1:8080\r\nready for connections".to_vec(),
    )?;
    let _ = runtime.pump_events_detailed_at(100)?;

    let snapshots = runtime.snapshot_all_session_recent_lines(20);
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].0, first_id);
    assert!(
        snapshots[0]
            .1
            .iter()
            .any(|line| line.contains("scrollback-error-01")),
        "recent lines must include lines scrolled above the 4-row viewport: {:?}",
        snapshots[0].1
    );
    assert!(
        snapshots[0]
            .1
            .iter()
            .any(|line| line.contains("viewport-line-06")),
        "recent lines must include live viewport lines: {:?}",
        snapshots[0].1
    );
    assert_eq!(snapshots[1].0, second_id);
    assert!(
        snapshots[1]
            .1
            .iter()
            .any(|line| line.contains("127.0.0.1:8080")),
        "recent lines must include every open Session: {:?}",
        snapshots[1].1
    );
    Ok(())
}

#[test]
fn runtime_agy_subagent_tray_stays_running_settles_idle_and_ignores_focus_out_redraws()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_a = runtime.spawn_local_session("agy-worker".into(), None)?;
    let session_b = runtime.spawn_local_session("agy-other".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(session_b));

    for session_id in [session_a, session_b] {
        runtime.session_backend_mut().set_liveness(
            session_id,
            Some(owo_mux_core::SessionProcessLiveness {
                foreground_job_active: true,
            }),
        )?;
        runtime
            .session_backend_mut()
            .push_output(session_id, b"\x1b[?1004h".to_vec())?;
    }

    let agy_two_subagents = concat!(
        "\x1b[2J\x1b[H",
        "Delegating tasks to workers.\r\n",
        "────────\r\n",
        "● Agent(self: Ticket #42 Worker) · Model X  Reading file · 4m52s\r\n",
        "● Agent(research: Codebase Audit) · Model X  Running command · 1m10s\r\n",
        "────────\r\n",
        ">\r\n",
        "────────\r\n",
        "agy · ctx 32% · main\r\n",
    );
    runtime
        .session_backend_mut()
        .push_output(session_a, agy_two_subagents.as_bytes().to_vec())?;
    runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_a)
            .map(|s| s.telemetry.active_subagents),
        Some(Some(2))
    );
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    let past_silence = 1_000 + owo_mux_core::SILENCE_DEBOUNCE_MS + 30_000;
    runtime.pump_events_at(past_silence)?;
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    let agy_clean_done = concat!(
        "\x1b[2J\x1b[H",
        "All checks passed and PR is ready.\r\n",
        "────────\r\n",
        ">\r\n",
        "────────\r\n",
        "agy · ctx 36% · ? for shortcuts\r\n",
    );
    let done_at = past_silence + 1_000;
    runtime
        .session_backend_mut()
        .push_output(session_a, agy_clean_done.as_bytes().to_vec())?;
    runtime.pump_events_at(done_at)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_a)
            .map(|s| s.telemetry.active_subagents),
        Some(None)
    );

    let settled_at = done_at + owo_mux_core::IDLE_PROMPT_SETTLE_MS;
    runtime.pump_events_at(settled_at)?;
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_a)
            .map(|s| s.unread_attention),
        Some(false)
    );

    let mut toast_center = owo_mux_core::ToastCenter::new();
    let mut bell = owo_mux_core::SimBellPlayer::new();
    let settings = owo_mux_core::NotificationSettings::default();
    assert!(!toast_center.sync_session_attention_transitions(
        runtime.controller().sessions(),
        &settings,
        settled_at,
        &mut bell,
    ));
    assert_eq!(bell.played_kinds().len(), 0);

    runtime.set_timestamp_ms(settled_at + 1_000);
    runtime.focus_session(session_a)?;
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_a)
            .map(|s| s.unread_attention),
        Some(false)
    );
    toast_center.sync_session_attention_transitions(
        runtime.controller().sessions(),
        &settings,
        settled_at + 1_000,
        &mut bell,
    );

    let switch_back_at = settled_at + 3_000;
    runtime.set_timestamp_ms(switch_back_at);
    runtime.focus_session(session_b)?;
    assert!(
        runtime
            .session_backend()
            .written_input(session_a)
            .is_some_and(|bytes| bytes.ends_with(owo_mux_core::FOCUS_OUT_SEQUENCE))
    );

    let mut focus_out_redraw = agy_clean_done.as_bytes().to_vec();
    focus_out_redraw.extend(std::iter::repeat_n(b' ', 320));
    runtime
        .session_backend_mut()
        .push_output(session_a, focus_out_redraw)?;
    runtime.pump_events_at(switch_back_at + 200)?;
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    runtime.pump_events_at(switch_back_at + 60_000)?;
    assert_eq!(
        runtime.controller().session(session_a).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_a)
            .map(|s| s.unread_attention),
        Some(false)
    );
    assert!(!toast_center.sync_session_attention_transitions(
        runtime.controller().sessions(),
        &settings,
        switch_back_at + 60_000,
        &mut bell,
    ));
    assert_eq!(bell.played_kinds().len(), 0);
    Ok(())
}

#[test]
fn runtime_settles_adopted_idle_pane_in_2s_through_redraws_and_flags_visible_error_prompt()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let active_shell = runtime.spawn_local_session("Focused".into(), None)?;
    let local_host_id = runtime.local_host_id().clone();

    let adopted_idle = runtime.adopt_session(&local_host_id, "Idle Agent".into(), None)?;
    let adopted_error = runtime.adopt_session(&local_host_id, "Error Agent".into(), None)?;
    let adopted_active = runtime.adopt_session(&local_host_id, "Active Agent".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(active_shell));

    let viewport_size = runtime.viewport_size();
    for session_id in [adopted_idle, adopted_error, adopted_active] {
        runtime
            .session_backend_mut()
            .spawn_session(owo_mux_core::SessionSpawnConfig {
                session_id,
                host_id: local_host_id.clone(),
                title: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
                initial_size: viewport_size,
            })?;
        runtime.session_backend_mut().set_liveness(
            session_id,
            Some(owo_mux_core::SessionProcessLiveness {
                foreground_job_active: true,
            }),
        )?;
    }

    let calm_idle_screen = concat!(
        "\x1b[2J\x1b[H",
        "Fixed the error handling in parser.rs.\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 18% · ? for shortcuts\r\n",
    );
    let statusline_error_screen = concat!(
        "\x1b[2J\x1b[H",
        "⚠ Statusline Error\r\n",
        "⎿  ⚠ Statusline error: command failed: exit status 127\r\n",
        "   Full logs at: /var/log/agent/statusline.log\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 24% · ? for shortcuts\r\n",
    );
    let active_work_screen = concat!(
        "\x1b[2J\x1b[H",
        "⠋ Thinking… (esc to interrupt · 4s)\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 28% · main\r\n",
    );

    runtime
        .session_backend_mut()
        .push_output(adopted_idle, calm_idle_screen.as_bytes().to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(adopted_error, statusline_error_screen.as_bytes().to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(adopted_active, active_work_screen.as_bytes().to_vec())?;
    runtime.pump_events_at(1_000)?;

    assert_eq!(
        runtime.controller().session(adopted_idle).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_error)
            .map(|s| s.status),
        Some(SessionStatus::Error)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime
        .session_backend_mut()
        .push_output(adopted_idle, calm_idle_screen.as_bytes().to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(adopted_error, statusline_error_screen.as_bytes().to_vec())?;
    runtime.pump_events_at(2_000)?;
    assert_eq!(
        runtime.controller().session(adopted_idle).map(|s| s.status),
        Some(SessionStatus::Running)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_error)
            .map(|s| s.status),
        Some(SessionStatus::Error)
    );

    let settle_at = 1_000 + owo_mux_core::IDLE_PROMPT_SETTLE_MS;
    runtime.pump_events_at(settle_at)?;
    assert_eq!(
        runtime.controller().session(adopted_idle).map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_idle)
            .map(|s| s.unread_attention),
        Some(false)
    );

    for redraw_at in [settle_at + 10_000, settle_at + 20_000] {
        runtime
            .session_backend_mut()
            .push_output(adopted_idle, calm_idle_screen.as_bytes().to_vec())?;
        runtime
            .session_backend_mut()
            .push_output(adopted_error, statusline_error_screen.as_bytes().to_vec())?;
        runtime.pump_events_at(redraw_at)?;
        assert_eq!(
            runtime.controller().session(adopted_idle).map(|s| s.status),
            Some(SessionStatus::Stopped)
        );
        assert_eq!(
            runtime
                .controller()
                .session(adopted_error)
                .map(|s| s.status),
            Some(SessionStatus::Error)
        );
    }

    let retry_at = settle_at + 25_000;
    runtime.set_timestamp_ms(retry_at);
    runtime.send_raw_input(adopted_error, b"retry\r")?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_error)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );
    runtime
        .session_backend_mut()
        .push_output(adopted_error, active_work_screen.as_bytes().to_vec())?;
    runtime.pump_events_at(retry_at + 1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_error)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    let active_done_at = retry_at + 2_000;
    runtime
        .session_backend_mut()
        .push_output(adopted_active, calm_idle_screen.as_bytes().to_vec())?;
    runtime.pump_events_at(active_done_at)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );
    runtime.pump_events_at(active_done_at + owo_mux_core::IDLE_PROMPT_SETTLE_MS)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.unread_attention),
        Some(false)
    );

    let interactive_question_screen = concat!(
        "\x1b[2J\x1b[H",
        "Which deployment target should I use?\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 29% · ? for shortcuts\r\n",
    );
    let prompt_at = active_done_at + owo_mux_core::IDLE_PROMPT_SETTLE_MS + 1_000;
    runtime.session_backend_mut().push_output(
        adopted_active,
        interactive_question_screen.as_bytes().to_vec(),
    )?;
    runtime.pump_events_at(prompt_at)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_active)
            .map(|s| s.unread_attention),
        Some(true)
    );
    Ok(())
}

#[test]
fn force_refresh_all_session_tracking_updates_focused_and_unfocused_sessions_immediately()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;

    let focused_error_then_idle =
        runtime.spawn_local_session("Agent-A".into(), Some("/repo/a".into()))?;
    let unfocused_interactive =
        runtime.spawn_local_session("Agent-B".into(), Some("/repo/b".into()))?;
    let unfocused_active_subagents =
        runtime.spawn_local_session("Agent-C".into(), Some("/repo/c".into()))?;
    let unfocused_liveness_and_cwd =
        runtime.spawn_local_session("Agent-D".into(), Some("/repo/d-old".into()))?;
    let unfocused_settling_idle =
        runtime.spawn_local_session("Agent-E".into(), Some("/repo/e".into()))?;

    runtime.focus_session(focused_error_then_idle)?;

    for session_id in [
        focused_error_then_idle,
        unfocused_interactive,
        unfocused_active_subagents,
        unfocused_liveness_and_cwd,
        unfocused_settling_idle,
    ] {
        runtime.session_backend_mut().set_liveness(
            session_id,
            Some(SessionProcessLiveness {
                foreground_job_active: true,
            }),
        )?;
    }

    let initial_working = concat!(
        "\x1b[2J\x1b[H",
        "⠋ Working… (esc to interrupt · 1s)\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "ctx 12%\r\n",
    );
    let calm_idle = concat!(
        "\x1b[2J\x1b[H",
        "Finished the requested refactor.\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 22% · ? for shortcuts\r\n",
    );

    for session_id in [
        focused_error_then_idle,
        unfocused_interactive,
        unfocused_active_subagents,
        unfocused_liveness_and_cwd,
    ] {
        runtime
            .session_backend_mut()
            .push_output(session_id, initial_working.as_bytes().to_vec())?;
    }
    runtime
        .session_backend_mut()
        .push_output(unfocused_settling_idle, calm_idle.as_bytes().to_vec())?;
    runtime.pump_events_at(1_000)?;

    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| s.telemetry.context_used_percent),
        Some(Some(12))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_settling_idle)
            .map(|s| s.status),
        Some(SessionStatus::Running)
    );

    let error_prompt_screen = concat!(
        "\x1b[2J\x1b[H",
        "⚠ Statusline Error\r\n",
        "⎿  ⚠ Statusline error: command failed: exit status 127\r\n",
        "────────────────────────────────────────\r\n",
        ">\r\n",
        "────────────────────────────────────────\r\n",
        "agy · ctx 63% · ? for shortcuts\r\n",
    );
    let interactive_prompt_screen = concat!(
        "\x1b[2J\x1b[H",
        "Do you want to run `cargo test`? (y/n)\r\n",
        "Enter to confirm · Esc to cancel\r\n",
        "claude · ctx 41%\r\n",
    );
    let active_subagents_screen = concat!(
        "\x1b[2J\x1b[H",
        "⠋ Thinking… (esc to interrupt · 8s)\r\n",
        "codex · ctx 78% · 2 subagents\r\n",
    );

    runtime.session_backend_mut().push_output(
        focused_error_then_idle,
        error_prompt_screen.as_bytes().to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        unfocused_interactive,
        interactive_prompt_screen.as_bytes().to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        unfocused_active_subagents,
        active_subagents_screen.as_bytes().to_vec(),
    )?;
    runtime.session_backend_mut().set_liveness(
        unfocused_liveness_and_cwd,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_working_directory(unfocused_liveness_and_cwd, Some("/repo/d-refreshed".into()))?;

    runtime.pump_events_at(1_100)?;
    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| (s.status, s.telemetry.context_used_percent)),
        Some((SessionStatus::Running, Some(12)))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_interactive)
            .map(|s| (s.status, s.telemetry.context_used_percent)),
        Some((SessionStatus::Running, Some(12)))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_active_subagents)
            .map(|s| (
                s.telemetry.context_used_percent,
                s.telemetry.active_subagents
            )),
        Some((Some(12), None))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_liveness_and_cwd)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/repo/d-old")
    );

    assert!(runtime.force_refresh_all_session_tracking()?);

    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| (s.status, s.telemetry.context_used_percent, s.detected_agent)),
        Some((
            SessionStatus::Error,
            Some(63),
            DetectedAgentKind::GeminiAntigravity
        ))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_interactive)
            .map(|s| (
                s.status,
                s.unread_attention,
                s.telemetry.context_used_percent,
                s.detected_agent
            )),
        Some((
            SessionStatus::NeedsAttention,
            true,
            Some(41),
            DetectedAgentKind::ClaudeCode
        ))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_active_subagents)
            .map(|s| (
                s.status,
                s.telemetry.context_used_percent,
                s.telemetry.active_subagents,
                s.detected_agent
            )),
        Some((
            SessionStatus::Running,
            Some(78),
            Some(2),
            DetectedAgentKind::Codex
        ))
    );
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_liveness_and_cwd)
            .map(|s| (
                s.status,
                s.working_directory.as_deref(),
                s.telemetry.context_used_percent,
                s.detected_agent
            )),
        Some((
            SessionStatus::Stopped,
            Some("/repo/d-refreshed"),
            None,
            DetectedAgentKind::Shell
        ))
    );

    runtime
        .session_backend_mut()
        .push_output(focused_error_then_idle, calm_idle.as_bytes().to_vec())?;
    runtime.pump_events_at(1_150)?;
    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| s.status),
        Some(SessionStatus::Error)
    );
    assert!(runtime.force_refresh_all_session_tracking()?);
    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| (s.status, s.telemetry.context_used_percent)),
        Some((SessionStatus::Stopped, Some(22)))
    );

    assert!(!runtime.force_refresh_all_session_tracking()?);

    let settle_at = 1_000 + owo_mux_core::IDLE_PROMPT_SETTLE_MS;
    runtime.set_timestamp_ms(settle_at);
    assert!(runtime.force_refresh_all_session_tracking()?);
    assert_eq!(
        runtime
            .controller()
            .session(unfocused_settling_idle)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    assert!(runtime.hard_redraw_active_session()?);
    runtime.session_backend_mut().push_output(
        focused_error_then_idle,
        b"SIGWINCH redraw burst that must stay suppressed on calm idle session".to_vec(),
    )?;
    runtime.pump_events_at(settle_at + 50)?;
    assert_eq!(
        runtime
            .controller()
            .session(focused_error_then_idle)
            .map(|s| s.status),
        Some(SessionStatus::Stopped)
    );

    Ok(())
}

#[test]
fn adopted_pty_session_prioritizes_explicit_status_over_pty_heuristics_and_auto_releases_dead_pid()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let pty_session = runtime.spawn_local_session("Local Shell".into(), None)?;
    let live_adopted = runtime.spawn_local_session("Secondary Shell".into(), None)?;
    let pure_external = runtime.register_external_app_session(
        "Standalone Tool".into(),
        owo_mux_core::ExternalAppTarget::new(
            Some("com.example.standalone".into()),
            None,
            Some(8800),
            None,
        )?,
        None,
    )?;

    runtime.adopt_external_app_session(
        pty_session,
        "Docked Viewer".into(),
        owo_mux_core::ExternalAppTarget::new(
            Some("com.example.viewer".into()),
            Some("Docked Viewer".into()),
            Some(7700),
            None,
        )?,
        None,
    )?;
    runtime.adopt_external_app_session(
        live_adopted,
        "Secondary Viewer".into(),
        owo_mux_core::ExternalAppTarget::new(None, Some("Secondary".into()), Some(7701), None)?,
        None,
    )?;
    runtime.focus_session(live_adopted)?;

    runtime.set_session_status_with_subtitle(
        pty_session,
        SessionStatus::NeedsAttention,
        Some("Approval required"),
    )?;
    assert_eq!(
        runtime
            .controller()
            .session(pty_session)
            .map(|s| (s.status, s.unread_attention)),
        Some((SessionStatus::NeedsAttention, true))
    );

    runtime.session_backend_mut().push_output(
        pty_session,
        b"\x1b]0;Clobber Title\x07\x1b]7501;state=working\x07stdout noise\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;
    runtime.pump_events_at(20_000)?;

    let still_attention = runtime
        .controller()
        .session(pty_session)
        .ok_or(CoreError::UnknownSession(pty_session))?;
    assert_eq!(still_attention.status, SessionStatus::NeedsAttention);
    assert_eq!(still_attention.title, "Docked Viewer");

    runtime.set_session_status_with_subtitle(
        pty_session,
        SessionStatus::Error,
        Some("Render error"),
    )?;
    runtime.session_backend_mut().push_output(
        pty_session,
        b"\x1b]7501;state=working\x07more output\r\n".to_vec(),
    )?;
    runtime.pump_events_at(25_000)?;
    assert_eq!(
        runtime.controller().session(pty_session).map(|s| s.status),
        Some(SessionStatus::Error)
    );

    let released_ids = runtime.release_dead_adopted_external_apps(|pid| pid == 7701);
    assert_eq!(released_ids, vec![pty_session]);

    let restored = runtime
        .controller()
        .session(pty_session)
        .ok_or(CoreError::UnknownSession(pty_session))?;
    assert!(!restored.is_external_app());
    assert_eq!(restored.title, "Local Shell");
    assert_eq!(restored.status, SessionStatus::Running);

    let still_live = runtime
        .controller()
        .session(live_adopted)
        .ok_or(CoreError::UnknownSession(live_adopted))?;
    assert!(still_live.is_adopted_external_app());
    assert_eq!(still_live.title, "Secondary Viewer");

    let standalone = runtime
        .controller()
        .session(pure_external)
        .ok_or(CoreError::UnknownSession(pure_external))?;
    assert!(standalone.is_external_app());
    assert!(!standalone.is_adopted_external_app());

    Ok(())
}

#[test]
fn runtime_apply_layer1_agent_telemetry_drives_status_and_subagents() -> Result<(), CoreError> {
    use owo_mux_core::{ProgramStatusState, SessionTelemetry};

    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("claude".into(), None)?;

    assert!(runtime.apply_layer1_agent_telemetry(
        session_id,
        Some(ProgramStatusState::Working),
        Some(SessionTelemetry {
            context_used_percent: Some(28),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        }),
        false,
        1_000,
    )?);
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    assert_eq!(session.status, SessionStatus::Running);
    assert_eq!(session.telemetry.context_used_percent, Some(28));
    assert_eq!(session.telemetry.active_subagents, Some(2));

    assert!(runtime.apply_layer1_agent_telemetry(
        session_id,
        Some(ProgramStatusState::Blocked),
        None,
        false,
        1_200,
    )?);
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );

    // `/clear` with `clear_context = true` removes stale context_used_percent cleanly.
    assert!(runtime.apply_layer1_agent_telemetry(
        session_id,
        Some(ProgramStatusState::Done),
        Some(SessionTelemetry {
            active_subagents: Some(0),
            ..SessionTelemetry::default()
        }),
        true,
        1_400,
    )?);
    let cleared = runtime
        .controller()
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    assert_eq!(cleared.status, SessionStatus::Stopped);
    assert_eq!(cleared.telemetry.active_subagents, Some(0));
    assert_eq!(cleared.telemetry.context_used_percent, None);
    Ok(())
}

#[test]
fn backend_error_retains_session_error_message_in_ctl_state_and_clears_on_recovery()
-> Result<(), CoreError> {
    use owo_mux_core::{JsonValue, serialize_session_payload};

    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("mini".into(), None)?;
    runtime
        .session_backend_mut()
        .push_error(session_id, "tmux new-window failed: bad working directory")?;

    let err = runtime.pump_events().err();
    assert!(
        err.is_some(),
        "expected pump_events to surface backend error"
    );

    let session = runtime
        .controller()
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    assert_eq!(session.status, SessionStatus::Error);
    assert_eq!(
        session.error_message.as_deref(),
        Some("tmux new-window failed: bad working directory")
    );

    let payload = serialize_session_payload(session, Some(session_id), None);
    assert_eq!(
        payload.get("status"),
        Some(&JsonValue::String("error".into()))
    );
    assert_eq!(
        payload.get("error_message"),
        Some(&JsonValue::String(
            "tmux new-window failed: bad working directory".into()
        ))
    );

    runtime.set_session_status_with_subtitle(session_id, SessionStatus::Running, None)?;
    let recovered = runtime
        .controller()
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    assert_eq!(recovered.error_message, None);
    let recovered_payload = serialize_session_payload(recovered, Some(session_id), None);
    assert_eq!(
        recovered_payload.get("error_message"),
        Some(&JsonValue::Null)
    );
    Ok(())
}

#[test]
fn non_zero_exit_populates_error_message_and_preserves_specific_backend_error()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let exit_only_session = runtime.spawn_local_session("exit-only".into(), None)?;
    runtime
        .session_backend_mut()
        .push_exit(exit_only_session, Some(127))?;
    runtime.pump_events()?;

    let exited = runtime
        .controller()
        .session(exit_only_session)
        .ok_or(CoreError::UnknownSession(exit_only_session))?;
    assert_eq!(exited.status, SessionStatus::Error);
    assert_eq!(
        exited.error_message.as_deref(),
        Some("Process exited with code 127")
    );

    let specific_session = runtime.spawn_local_session("specific-error".into(), None)?;
    runtime
        .session_backend_mut()
        .push_error(specific_session, "ssh handshake failed: permission denied")?;
    let _ = runtime.pump_events();
    runtime
        .session_backend_mut()
        .push_exit(specific_session, Some(255))?;
    runtime.pump_events()?;

    let preserved = runtime
        .controller()
        .session(specific_session)
        .ok_or(CoreError::UnknownSession(specific_session))?;
    assert_eq!(preserved.status, SessionStatus::Error);
    assert_eq!(
        preserved.error_message.as_deref(),
        Some("ssh handshake failed: permission denied")
    );
    Ok(())
}

#[test]
fn parse_rename_slash_command_handles_valid_whitespace_quotes_control_chars_and_clamping() {
    use owo_mux_core::parse_rename_slash_command;

    assert_eq!(
        parse_rename_slash_command("/rename Fix auth flow"),
        Some("Fix auth flow".to_string())
    );
    assert_eq!(
        parse_rename_slash_command("  /RENAME   Fix auth flow  "),
        Some("Fix auth flow".to_string())
    );
    assert_eq!(
        parse_rename_slash_command("/rename \"Quoted Title\""),
        Some("Quoted Title".to_string())
    );
    assert_eq!(
        parse_rename_slash_command("/rename 'Single Quoted'"),
        Some("Single Quoted".to_string())
    );
    assert_eq!(
        parse_rename_slash_command("/rename Fix\x07\x00auth\tflow"),
        Some("Fixauth flow".to_string())
    );

    let overlong = format!("/rename {}", "a".repeat(MAX_SESSION_TITLE_CHARS + 12));
    assert_eq!(
        parse_rename_slash_command(&overlong).map(|s| s.chars().count()),
        Some(MAX_SESSION_TITLE_CHARS)
    );

    for ignored in [
        "",
        "/rename",
        "/rename   ",
        "/rename \"   \"",
        "/rename \x07\x1b",
        "/rename-tab foo",
        "/renamed foo",
        "echo /rename foo",
        "/clear",
    ] {
        assert_eq!(
            parse_rename_slash_command(ignored),
            None,
            "expected {ignored:?} to be ignored"
        );
    }
}

#[test]
fn runtime_terminal_rename_slash_command_renames_capable_agent_session_and_ignores_plain_shell()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let agent_session = runtime.spawn_local_session("claude".into(), None)?;
    runtime
        .session_backend_mut()
        .set_foreground_command(agent_session, Some("claude".into()))?;
    runtime.pump_events_detailed_at(500)?;
    assert_eq!(
        runtime
            .controller()
            .session(agent_session)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );

    // Type `/rename Fix authx` + Backspace + ` flow` + Enter across multiple chunks.
    runtime.send_raw_input(agent_session, b"/rename Fix authx")?;
    runtime.send_raw_input(agent_session, &[0x7f])?;
    runtime.send_raw_input(agent_session, b" flow\r")?;

    assert_eq!(
        session_title(&runtime, agent_session).as_deref(),
        Some("Fix auth flow")
    );
    assert_eq!(session_user_named(&runtime, agent_session), Some(true));

    // Bracketed-paste `/rename` + Enter also works and pins against later OSC titles.
    runtime.send_raw_input(
        agent_session,
        b"\x1b[200~/rename Pasted Name\x1b[201~\r",
    )?;
    assert_eq!(
        session_title(&runtime, agent_session).as_deref(),
        Some("Pasted Name")
    );
    runtime
        .session_backend_mut()
        .push_output(agent_session, b"\x1b]2;Transient Agent Title\x07".to_vec())?;
    runtime.pump_events_detailed_at(1_000)?;
    assert_eq!(
        session_title(&runtime, agent_session).as_deref(),
        Some("Pasted Name")
    );

    // Plain shell session ignores `/rename` so shell input never mutates the sidebar name.
    let shell_session = runtime.spawn_local_session("zsh".into(), None)?;
    assert_eq!(
        runtime
            .controller()
            .session(shell_session)
            .map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );
    runtime.send_raw_input(shell_session, b"/rename Should Ignore\r")?;
    assert_eq!(
        session_title(&runtime, shell_session).as_deref(),
        Some("zsh")
    );
    assert_eq!(session_user_named(&runtime, shell_session), Some(false));
    Ok(())
}

#[test]
fn helper_stays_docked_when_idle_and_marks_pty_exited_only_on_process_exit()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    runtime.set_session_helper(helper_id, true)?;

    // Simulating an idle agent turn (`SessionStatus::Stopped`) must NOT mark `pty_exited`
    // or remove the Helper from `helper_session_id()` / `helper_session_ids()`.
    runtime.set_session_status_with_subtitle(helper_id, SessionStatus::Stopped, None)?;
    assert_eq!(
        runtime.controller().session(helper_id).map(|s| s.pty_exited),
        Some(false)
    );
    assert_eq!(runtime.controller().helper_session_id(), Some(helper_id));
    assert!(runtime.controller().helper_session_ids().contains(&helper_id));

    // Actual PTY exit with code 0 marks `pty_exited = true`, marks chrome_dirty even though
    // status was already `Stopped`, and clears `helper_session_id()` / `helper_session_ids()`.
    runtime.session_backend_mut().push_exit(helper_id, Some(0))?;
    let outcome = runtime.pump_events_detailed_at(2_000)?;
    assert!(outcome.chrome_dirty);
    assert_eq!(
        runtime.controller().session(helper_id).map(|s| s.pty_exited),
        Some(true)
    );
    assert_eq!(runtime.controller().helper_session_id(), None);
    assert!(runtime.controller().helper_session_ids().is_empty());

    // Non-zero PTY exit sets both `pty_exited = true` and `SessionStatus::Error`.
    let helper2 = runtime.spawn_local_session("OwO Helper".into(), None)?;
    runtime.set_session_helper(helper2, true)?;
    runtime.session_backend_mut().push_exit(helper2, Some(1))?;
    let outcome2 = runtime.pump_events_detailed_at(3_000)?;
    assert!(outcome2.chrome_dirty);
    assert_eq!(
        runtime
            .controller()
            .session(helper2)
            .map(|s| (s.pty_exited, s.status)),
        Some((true, SessionStatus::Error))
    );
    assert_eq!(runtime.controller().helper_session_id(), None);
    Ok(())
}

#[test]
fn runtime_filters_isp_bare_hostnames_on_both_osc_and_tmux_pane_titles() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    let bare_hostnames = [
        "constdealserrno.attlocal.net",
        "macmini.home",
        "gateway.fios-router.home",
        "nas.fritz.box",
        "worker.localnet",
        "printer.home.local",
        "devbox.corp",
    ];

    for (idx, hostname) in bare_hostnames.iter().enumerate() {
        let osc = format!("\x1b]2;{hostname}\x07");
        runtime
            .session_backend_mut()
            .push_output(session_id, osc.into_bytes())?;
        let osc_poll = runtime.pump_events_detailed_at(500 + (idx as u64) * 100)?;
        assert!(
            !osc_poll.chrome_dirty,
            "OSC title `{hostname}` must be filtered as bare hostname"
        );
        assert_eq!(session_title(&runtime, session_id).as_deref(), Some("zsh"));

        runtime
            .session_backend_mut()
            .set_pane_title(session_id, Some((*hostname).into()))?;
        let pane_poll = runtime.pump_events_detailed_at(2_000 + (idx as u64) * 500)?;
        assert!(
            !pane_poll.chrome_dirty,
            "tmux pane_title `{hostname}` must be filtered as bare hostname"
        );
        assert_eq!(session_title(&runtime, session_id).as_deref(), Some("zsh"));
    }

    // Real non-hostname OSC title still applies when unnamed.
    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]2;Auth Refactor\x07".to_vec())?;
    let real_poll = runtime.pump_events_detailed_at(10_000)?;
    assert!(real_poll.chrome_dirty);
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("Auth Refactor")
    );

    // Subsequent bare-hostname OSC 0/2 cannot clobber the real title either.
    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]0;constdealserrno.attlocal.net\x07".to_vec())?;
    let clobber_poll = runtime.pump_events_detailed_at(10_500)?;
    assert!(!clobber_poll.chrome_dirty);
    assert_eq!(
        session_title(&runtime, session_id).as_deref(),
        Some("Auth Refactor")
    );
    Ok(())
}

#[test]
fn runtime_auto_names_unnamed_generic_sessions_from_working_directory_and_skips_home_and_root()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let mini_id = HostId::new("mini");
    runtime.register_host(Host::remote_ssh(mini_id.clone(), "Mac mini", "mini"))?;

    let zsh_session = runtime.spawn_local_session("zsh".into(), None)?;
    let zsh_num_session = runtime.spawn_local_session("zsh #2".into(), None)?;
    let mini_num_session =
        runtime.spawn_session(&mini_id, "mini #2".into(), None, Vec::new(), None)?;
    let local_num_session = runtime.spawn_local_session("Local #3".into(), None)?;
    let terminal_session = runtime.spawn_local_session("Terminal".into(), None)?;
    let bare_host_session =
        runtime.spawn_local_session("constdealserrno.attlocal.net".into(), None)?;
    let pinned_session = runtime.spawn_local_session("zsh".into(), None)?;
    runtime.rename_session(pinned_session, "Pinned Tab".into())?;
    let custom_unpinned_session = runtime.spawn_local_session("codex".into(), None)?;

    // Root and $HOME-like directories must be skipped for auto-naming.
    for (at_ms, osc7) in [
        (500, b"\x1b]7;file://local/\x07".to_vec()),
        (600, b"\x1b]7;file://local/Users/constdecimalserrno\x07".to_vec()),
        (700, b"\x1b]7;file://local/home/ubuntu\x07".to_vec()),
    ] {
        runtime
            .session_backend_mut()
            .push_output(zsh_session, osc7)?;
        runtime.pump_events_detailed_at(at_ms)?;
        assert_eq!(
            session_title(&runtime, zsh_session).as_deref(),
            Some("zsh")
        );
    }

    // Real project CWD auto-names generic placeholder sessions while keeping user_named = false.
    runtime.session_backend_mut().push_output(
        zsh_session,
        b"\x1b]7;file://local/Volumes/Tabletop/Office/OwO/owo-mux\x07".to_vec(),
    )?;
    runtime
        .session_backend_mut()
        .set_working_directory(zsh_num_session, Some("/Users/chris/projects/api".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(mini_num_session, Some("/home/ubuntu/wsd".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(local_num_session, Some("/workspace/blog".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(terminal_session, Some("/workspace/snake".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(bare_host_session, Some("/workspace/dnd".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(pinned_session, Some("/workspace/ignored".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(custom_unpinned_session, Some("/workspace/ignored".into()))?;

    let outcome = runtime.pump_events_detailed_at(2_000)?;
    assert!(outcome.chrome_dirty);

    assert_eq!(
        session_title(&runtime, zsh_session).as_deref(),
        Some("owo-mux")
    );
    assert_eq!(session_user_named(&runtime, zsh_session), Some(false));
    assert_eq!(
        session_title(&runtime, zsh_num_session).as_deref(),
        Some("api")
    );
    assert_eq!(session_user_named(&runtime, zsh_num_session), Some(false));
    assert_eq!(
        session_title(&runtime, mini_num_session).as_deref(),
        Some("wsd")
    );
    assert_eq!(session_user_named(&runtime, mini_num_session), Some(false));
    assert_eq!(
        session_title(&runtime, local_num_session).as_deref(),
        Some("blog")
    );
    assert_eq!(session_title(&runtime, terminal_session).as_deref(), Some("snake"));
    assert_eq!(session_title(&runtime, bare_host_session).as_deref(), Some("dnd"));
    assert_eq!(
        session_title(&runtime, pinned_session).as_deref(),
        Some("Pinned Tab")
    );
    assert_eq!(
        session_title(&runtime, custom_unpinned_session).as_deref(),
        Some("codex")
    );

    // Unnamed CWD-derived session can still be renamed by an agent OSC title later.
    runtime
        .session_backend_mut()
        .push_output(zsh_session, b"\x1b]2;Claude Code\x07".to_vec())?;
    runtime.pump_events_detailed_at(2_500)?;
    assert_eq!(
        session_title(&runtime, zsh_session).as_deref(),
        Some("Claude Code")
    );
    assert_eq!(session_user_named(&runtime, zsh_session), Some(false));
    Ok(())
}

#[test]
fn title_helpers_classify_custom_tmux_windows_generic_placeholders_and_cwd_basenames() {
    use owo_mux_core::{
        auto_session_title_from_working_directory_with_home, is_bare_hostname_title,
        is_custom_tmux_window_name, is_generic_placeholder_title, resolve_created_session_title,
    };

    let local_host = Host::local(HostId::new("local"), "Local");
    let mini_host = Host::remote_ssh(HostId::new("mini"), "Mac mini", "mini");

    for generic_shell in ["zsh", "bash", "sh", "fish", "tcsh", "dash", "tmux", "login"] {
        assert!(
            !is_custom_tmux_window_name(generic_shell, Some(&local_host)),
            "{generic_shell} must not be treated as custom window_name"
        );
    }
    assert!(!is_custom_tmux_window_name("", Some(&local_host)));
    assert!(!is_custom_tmux_window_name("   ", Some(&local_host)));
    assert!(!is_custom_tmux_window_name("mini #2", Some(&mini_host)));
    assert!(!is_custom_tmux_window_name("Local #3", Some(&local_host)));
    assert!(!is_custom_tmux_window_name(
        "constdealserrno.attlocal.net",
        Some(&local_host)
    ));
    assert!(!is_custom_tmux_window_name("mini", Some(&mini_host)));

    assert!(is_custom_tmux_window_name("api", Some(&local_host)));
    assert!(is_custom_tmux_window_name("Auth Refactor", Some(&mini_host)));
    assert!(is_custom_tmux_window_name("Issue #608", Some(&local_host)));

    assert!(is_generic_placeholder_title("zsh #2", Some(&local_host)));
    assert!(is_generic_placeholder_title("mini #4", Some(&mini_host)));
    assert!(is_generic_placeholder_title("Local #1", Some(&local_host)));
    assert!(is_generic_placeholder_title("Terminal", Some(&local_host)));
    assert!(is_generic_placeholder_title("owo-mux:zsh", Some(&mini_host)));
    assert!(!is_generic_placeholder_title("owo-mux", Some(&local_host)));

    assert!(is_bare_hostname_title(
        "constdealserrno.attlocal.net",
        Some(&local_host)
    ));
    assert!(is_bare_hostname_title("router.fios-router.home", None));
    assert!(is_bare_hostname_title("nas.fritz.box", None));
    assert!(is_bare_hostname_title("box.localnet", None));
    assert!(is_bare_hostname_title("printer.home.local", None));
    assert!(is_bare_hostname_title("laptop.corp", None));
    assert!(is_bare_hostname_title("node.home", None));

    assert_eq!(
        auto_session_title_from_working_directory_with_home("/", Some("/var/home/dev")),
        None
    );
    assert_eq!(
        auto_session_title_from_working_directory_with_home("/var/home/dev", Some("/var/home/dev")),
        None
    );
    assert_eq!(
        auto_session_title_from_working_directory_with_home("/Users/alice", Some("/var/home/dev")),
        None
    );
    assert_eq!(
        auto_session_title_from_working_directory_with_home("/home/ubuntu", Some("/var/home/dev")),
        None
    );
    assert_eq!(
        auto_session_title_from_working_directory_with_home(
            "/Users/alice/projects/owo-mux/",
            Some("/Users/alice")
        )
        .as_deref(),
        Some("owo-mux")
    );

    assert_eq!(
        resolve_created_session_title(Some("  Worker  "), Some("/tmp/repo"), "mini #2".into()),
        ("Worker".into(), true)
    );
    assert_eq!(
        resolve_created_session_title(Some("   "), None, "mini #2".into()),
        ("mini #2".into(), false)
    );
    assert_eq!(
        resolve_created_session_title(None, Some("/Users/alice/owo-mux"), "mini #2".into()),
        ("owo-mux".into(), false)
    );
    assert_eq!(
        resolve_created_session_title(None, Some("/Users/alice"), "mini #2".into()),
        ("mini #2".into(), false)
    );
}
