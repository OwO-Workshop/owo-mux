use code_buddy_core::{
    CockpitController, CockpitRuntime, CoreError, Host, HostId, SILENCE_DEBOUNCE_MS,
    SessionBackend, SessionProcessLiveness, SessionSpawnConfig, SessionStatus, SimSessionBackend,
    SimTerminalBackend, TerminalSize,
};

fn failing_terminal_factory(_size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Err(CoreError::backend(
        "sim terminal factory",
        "injected failure",
    ))
}

#[test]
fn controller_register_host_adds_remote_host_and_rejects_duplicate() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
    let mini = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");

    controller.register_host(mini.clone())?;
    assert_eq!(controller.hosts().len(), 2);
    assert_eq!(controller.hosts()[1].id, HostId::new("mini"));
    assert!(controller.hosts()[1].is_lid_safe);

    assert!(matches!(
        controller.register_host(mini),
        Err(CoreError::BackendFailure { .. })
    ));
    Ok(())
}

#[test]
fn runtime_adopt_session_preserves_active_focus_and_rolls_back_on_terminal_error()
-> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let mini_host = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");

    let mut runtime = CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
    );
    runtime.register_host(mini_host.clone())?;

    let local_id = runtime.spawn_local_session("local-shell".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(local_id));

    // Adopting a remote pane must NOT steal focus from the currently active local Session.
    let adopted_id = runtime.adopt_session(
        &mini_host.id,
        "work:claude".into(),
        Some("/Volumes/Tabletop".into()),
    )?;
    assert_eq!(runtime.controller().active_session_id(), Some(local_id));
    assert_eq!(runtime.controller().sessions().len(), 2);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|session| &session.host_id),
        Some(&mini_host.id)
    );

    // Reject unknown host without mutating state.
    let unknown = HostId::new("unknown");
    assert_eq!(
        runtime.adopt_session(&unknown, "bad".into(), None),
        Err(CoreError::UnknownHost(unknown))
    );
    assert_eq!(runtime.controller().sessions().len(), 2);

    // Roll back cleanly if terminal factory fails.
    let mut failing_runtime = CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
        SimSessionBackend::new(),
        size,
        failing_terminal_factory,
    );
    failing_runtime.register_host(mini_host.clone())?;
    assert!(matches!(
        failing_runtime.adopt_session(&mini_host.id, "work".into(), None),
        Err(CoreError::BackendFailure { .. })
    ));
    assert!(failing_runtime.controller().sessions().is_empty());
    assert_eq!(failing_runtime.controller().active_session_id(), None);
    Ok(())
}

#[test]
fn runtime_adopt_session_registers_state_detector_for_layer2_liveness() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let mini_host = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");

    let mut runtime = CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
    );
    runtime.register_host(mini_host.clone())?;
    runtime.set_window_focused(false)?;

    let adopted_id = runtime.adopt_session(&mini_host.id, "mini:claude".into(), None)?;
    runtime
        .session_backend_mut()
        .spawn_session(SessionSpawnConfig {
            session_id: adopted_id,
            host_id: mini_host.id,
            title: None,
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: size,
        })?;

    runtime.session_backend_mut().set_liveness(
        adopted_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    let _ = runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime.controller().session(adopted_id).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    runtime.session_backend_mut().set_liveness(
        adopted_id,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    let _ = runtime.pump_events_at(2_000)?;
    let _ = runtime.pump_events_at(2_000 + SILENCE_DEBOUNCE_MS + 1_000)?;
    assert_eq!(
        runtime.controller().session(adopted_id).map(|s| s.status),
        Some(SessionStatus::NeedsAttention)
    );
    Ok(())
}
