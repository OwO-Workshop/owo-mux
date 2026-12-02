#![cfg(feature = "sim")]

use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, SessionBackend, SessionId,
    SessionStatus, SimSessionBackend, SimTerminalBackend, TerminalKeyInput, TerminalSize,
    WORKING_DIRECTORY_POLL_INTERVAL_MS,
};

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    ))
}

#[test]
fn runtime_spawns_routes_output_ignores_osc_title_updates_pwd_forwards_input_and_handles_exit()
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
        b"\x07\x1b]0;claude-code\x07\x1b]2;codex\x1b\\\x1b]7;file://mbp/Users/dev\x07ready"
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
        Some("zsh")
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Users/dev")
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

#[test]
fn runtime_rename_session_updates_title_rejects_blank_and_survives_osc_title_sequences()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("zsh".into(), None)?;

    runtime.rename_session(session_id, "  My Build Agent  ".into())?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("My Build Agent")
    );

    assert_eq!(
        runtime.rename_session(session_id, "   \t ".into()),
        Err(CoreError::EmptySessionTitle)
    );
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("My Build Agent")
    );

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
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("My Build Agent")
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
    let remote_host_id = HostId::new("mini");
    runtime.register_host(Host::remote_ssh(remote_host_id.clone(), "Mac Mini", "mini"))?;

    let local_id = runtime.spawn_local_session("zsh".into(), None)?;
    let adopted_id = runtime.adopt_session(
        &remote_host_id,
        "mini:0".into(),
        Some("file://mini.local/Volumes/Tabletop/".into()),
    )?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop")
    );
    let viewport_size = runtime.viewport_size();
    // Re-register adopted session in the sim backend so sim can report its polled cwd.
    runtime
        .session_backend_mut()
        .spawn_session(code_buddy_core::SessionSpawnConfig {
            session_id: adopted_id,
            host_id: remote_host_id,
            title: None,
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: viewport_size,
        })?;

    runtime.session_backend_mut().set_working_directory(
        local_id,
        Some("/Volumes/Tabletop/Office/code-buddy/".into()),
    )?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/Volumes/Tabletop/Office/blog".into()))?;

    assert!(runtime.pump_events_at(100)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/code-buddy")
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/blog")
    );

    runtime
        .session_backend_mut()
        .set_working_directory(local_id, Some("/Volumes/Tabletop/Office/other-repo".into()))?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/Volumes/Tabletop/Office/health".into()))?;
    assert!(!runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS - 1)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/code-buddy")
    );

    assert!(runtime.pump_events_at(100 + WORKING_DIRECTORY_POLL_INTERVAL_MS)?);
    assert_eq!(
        runtime
            .controller()
            .session(local_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/other-repo")
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/health")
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
        Some("/Volumes/Tabletop/Office/other-repo")
    );

    runtime.focus_session(adopted_id)?;
    runtime
        .session_backend_mut()
        .set_working_directory(adopted_id, Some("/Volumes/Tabletop/Office/snake".into()))?;
    assert!(runtime.refresh_active_session_working_directory()?);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop/Office/snake")
    );
    assert!(!runtime.refresh_active_session_working_directory()?);
    Ok(())
}

#[test]
fn runtime_exposes_configured_local_host_id_and_forwards_spawn_title() -> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mini_id = HostId::new("mini");
    let mut runtime = CockpitRuntime::new(
        Host::local(mini_id.clone(), "Mac Mini"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );

    assert_eq!(runtime.local_host_id(), &mini_id);

    let session_id = runtime.spawn_session(
        &mini_id,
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
        Host::local(HostId::new("mbp"), "MacBook Pro"),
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
    Ok(())
}

#[test]
fn dropped_path_paste_targets_captured_session_across_session_switches_and_handles_closed_session()
-> Result<(), CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );
    let remote_host = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");
    runtime.register_host(remote_host)?;

    let target_session = runtime.spawn_session(
        &HostId::new("mini"),
        "mini-agent".into(),
        None,
        Vec::new(),
        None,
    )?;
    let other_session = runtime.spawn_local_session("mbp-shell".into(), None)?;
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(other_session)
    );

    let payload = "/Volumes/Tabletop/.tmp/code-buddy-drops/d1/spec.md";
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
        Host::local(HostId::new("mbp"), "MacBook Pro"),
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
