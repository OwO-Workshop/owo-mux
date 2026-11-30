use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, SessionStatus, SimSessionBackend,
    SimTerminalBackend, TerminalKeyInput, TerminalSize,
};

type SimRuntime = CockpitRuntime<
    SimSessionBackend,
    SimTerminalBackend,
    fn(TerminalSize) -> Result<SimTerminalBackend, CoreError>,
>;

fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
    let initial_size = TerminalSize::new(40, 10, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal as fn(TerminalSize) -> Result<SimTerminalBackend, CoreError>,
    ))
}

#[test]
fn runtime_spawns_routes_output_updates_title_forwards_input_and_handles_exit()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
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

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]0;claude-code\x07ready".to_vec())?;
    let changed = runtime.pump_events()?;
    assert!(changed);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.title.as_str()),
        Some("claude-code")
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
fn runtime_nonzero_exit_marks_error_and_resize_updates_all_sessions() -> Result<(), CoreError> {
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
    Ok(())
}
