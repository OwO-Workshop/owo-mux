#![cfg(feature = "sim")]

use owo_mux_core::{
    BuddyId, ClamshellBehavior, CoreError, DEFAULT_KEEP_ALIVE_REASON, DetectedAgentKind, Host,
    HostId, KeepAliveController, KeepAliveState, PowerAssertion, PowerAssertionHandle,
    PowerEnvironment, PowerSource, Session, SessionId, SessionStatus, SessionTelemetry,
    SimPowerAssertion, classify_clamshell_behavior, lid_safe_badge_label,
};

#[test]
fn toggle_acquires_and_releases_assertion_idempotently() -> Result<(), CoreError> {
    let initial_env = PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    };
    let sim = SimPowerAssertion::new(initial_env);
    let observer = sim.clone();
    let mut controller = KeepAliveController::new(sim);

    assert!(!controller.is_enabled());
    assert_eq!(controller.active_handle(), None);
    assert_eq!(controller.state(), KeepAliveState::default());

    let refreshed = controller.refresh_environment()?;
    assert_eq!(refreshed, initial_env);
    assert_eq!(
        controller.state(),
        KeepAliveState {
            enabled: false,
            on_ac_power: true,
            external_display_connected: true,
        }
    );

    let state_on = controller.enable()?;
    assert!(state_on.enabled);
    assert!(controller.is_enabled());
    let handle = controller.active_handle();
    assert_eq!(handle, Some(PowerAssertionHandle::new(1)));
    assert_eq!(observer.acquire_count()?, 1);
    assert_eq!(observer.active_handle_count()?, 1);
    assert_eq!(
        observer.active_reasons()?,
        vec![DEFAULT_KEEP_ALIVE_REASON.to_string()]
    );

    let state_still_on = controller.enable()?;
    assert_eq!(state_still_on, state_on);
    assert_eq!(observer.acquire_count()?, 1);
    assert_eq!(observer.active_handle_count()?, 1);

    let state_off = controller.toggle()?;
    assert!(!state_off.enabled);
    assert!(!controller.is_enabled());
    assert_eq!(controller.active_handle(), None);
    assert_eq!(observer.active_handle_count()?, 0);
    assert_eq!(observer.release_count()?, 1);

    let state_still_off = controller.disable()?;
    assert_eq!(state_still_off, state_off);
    assert_eq!(observer.release_count()?, 1);

    let state_re_enabled = controller.toggle()?;
    assert!(state_re_enabled.enabled);
    assert_eq!(
        controller.active_handle(),
        Some(PowerAssertionHandle::new(2))
    );
    assert_eq!(observer.acquire_count()?, 2);
    assert_eq!(observer.active_handle_count()?, 1);

    Ok(())
}

#[test]
fn dropping_keep_alive_controller_releases_active_assertion() -> Result<(), CoreError> {
    let sim = SimPowerAssertion::new(PowerEnvironment::default());
    let observer = sim.clone();

    {
        let mut controller = KeepAliveController::new(sim);
        controller.enable()?;
        assert_eq!(observer.active_handle_count()?, 1);
        assert_eq!(observer.release_count()?, 0);
    }

    assert_eq!(observer.active_handle_count()?, 0);
    assert_eq!(observer.release_count()?, 1);

    let idle_sim = SimPowerAssertion::new(PowerEnvironment::default());
    let idle_observer = idle_sim.clone();
    {
        let _controller = KeepAliveController::new(idle_sim);
    }
    assert_eq!(idle_observer.acquire_count()?, 0);
    assert_eq!(idle_observer.release_count()?, 0);

    Ok(())
}

#[test]
fn acquire_and_release_failures_preserve_state_and_return_exact_error() -> Result<(), CoreError> {
    let sim = SimPowerAssertion::new(PowerEnvironment {
        source: PowerSource::Battery,
        external_display_connected: false,
    });
    sim.fail_next_acquire("powerd refused assertion")?;
    let observer = sim.clone();
    let mut controller = KeepAliveController::new(sim);

    assert_eq!(
        controller.enable(),
        Err(CoreError::BackendFailure {
            context: "acquire_idle_sleep_assertion".into(),
            message: "powerd refused assertion".into(),
        })
    );
    assert!(!controller.is_enabled());
    assert_eq!(controller.active_handle(), None);
    assert_eq!(observer.active_handle_count()?, 0);

    controller.enable()?;
    let active_handle = controller.active_handle();
    assert_eq!(active_handle, Some(PowerAssertionHandle::new(1)));

    observer.fail_next_release("IOKit release timeout")?;
    assert_eq!(
        controller.disable(),
        Err(CoreError::BackendFailure {
            context: "release_assertion".into(),
            message: "IOKit release timeout".into(),
        })
    );
    assert!(controller.is_enabled());
    assert_eq!(controller.active_handle(), active_handle);
    assert_eq!(observer.active_handle_count()?, 1);

    controller.disable()?;
    assert!(!controller.is_enabled());
    assert_eq!(observer.active_handle_count()?, 0);

    let mut direct_sim = SimPowerAssertion::new(PowerEnvironment::default());
    let bogus = PowerAssertionHandle::new(999);
    assert_eq!(
        direct_sim.release_assertion(bogus),
        Err(CoreError::BackendFailure {
            context: "release_assertion".into(),
            message: "unknown power assertion handle 999".into(),
        })
    );

    Ok(())
}

#[test]
fn refresh_environment_updates_state_and_preserves_prior_on_probe_failure() -> Result<(), CoreError>
{
    let ac_env = PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    };
    let sim = SimPowerAssertion::new(ac_env);
    let observer = sim.clone();
    let mut controller = KeepAliveController::new(sim);

    assert_eq!(controller.refresh_environment()?, ac_env);
    assert_eq!(controller.environment(), ac_env);

    observer.fail_next_probe("IOPS unavailable")?;
    assert_eq!(
        controller.refresh_environment(),
        Err(CoreError::BackendFailure {
            context: "probe_environment".into(),
            message: "IOPS unavailable".into(),
        })
    );
    assert_eq!(controller.environment(), ac_env);

    let battery_env = PowerEnvironment {
        source: PowerSource::Battery,
        external_display_connected: false,
    };
    observer.set_environment(battery_env)?;
    assert_eq!(controller.refresh_environment()?, battery_env);
    assert_eq!(
        controller.state(),
        KeepAliveState {
            enabled: false,
            on_ac_power: false,
            external_display_connected: false,
        }
    );

    Ok(())
}

#[test]
fn clamshell_classification_is_honest_for_every_power_and_display_combination()
-> Result<(), CoreError> {
    let ac_with_display = PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    };
    let ac_without_display = PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: false,
    };
    let battery_with_display = PowerEnvironment {
        source: PowerSource::Battery,
        external_display_connected: true,
    };
    let battery_without_display = PowerEnvironment {
        source: PowerSource::Battery,
        external_display_connected: false,
    };
    let ups_with_display = PowerEnvironment {
        source: PowerSource::Ups,
        external_display_connected: true,
    };
    let unknown_env = PowerEnvironment::default();

    assert_eq!(
        classify_clamshell_behavior(false, ac_with_display),
        ClamshellBehavior::IdleSleepAllowed
    );
    assert_eq!(
        classify_clamshell_behavior(false, battery_without_display),
        ClamshellBehavior::IdleSleepAllowed
    );
    assert_eq!(
        classify_clamshell_behavior(true, ac_with_display),
        ClamshellBehavior::AppleClamshellSupported
    );
    assert_eq!(
        classify_clamshell_behavior(true, ac_without_display),
        ClamshellBehavior::IdleOnlyAcNoExternalDisplay
    );
    assert_eq!(
        classify_clamshell_behavior(true, battery_with_display),
        ClamshellBehavior::IdleOnlyOnBattery
    );
    assert_eq!(
        classify_clamshell_behavior(true, battery_without_display),
        ClamshellBehavior::IdleOnlyOnBattery
    );
    assert_eq!(
        classify_clamshell_behavior(true, ups_with_display),
        ClamshellBehavior::IdleOnlyOnBattery
    );
    assert_eq!(
        classify_clamshell_behavior(true, unknown_env),
        ClamshellBehavior::IdleOnlyUnknownPower
    );

    let battery_sim = SimPowerAssertion::new(battery_without_display);
    let mut battery_controller = KeepAliveController::new(battery_sim);
    battery_controller.refresh_environment()?;
    battery_controller.enable()?;
    let battery_summary = battery_controller.summary(&[], &[]);
    assert_eq!(
        battery_summary.clamshell_behavior,
        ClamshellBehavior::IdleOnlyOnBattery
    );
    assert!(battery_summary.lid_warning.contains("battery"));
    assert!(battery_summary.lid_warning.contains("sleeps"));

    let ups_sim = SimPowerAssertion::new(ups_with_display);
    let mut ups_controller = KeepAliveController::new(ups_sim);
    ups_controller.refresh_environment()?;
    ups_controller.enable()?;
    let ups_summary = ups_controller.summary(&[], &[]);
    assert_eq!(ups_summary.button_label, "Keep Alive: On (UPS)");
    assert!(ups_summary.headline.contains("UPS"));
    assert!(ups_summary.lid_warning.contains("UPS"));

    Ok(())
}

#[test]
fn remote_host_lid_safe_badges_trim_names_and_count_only_live_sessions() -> Result<(), CoreError> {
    let local = Host::local(HostId::new("local"), "Local");
    let devbox = Host::remote_ssh(HostId::new("devbox"), "Dev Box", " devbox ");
    let blank_remote = Host::remote_ssh(HostId::new("   "), "Unnamed", "   ");

    assert_eq!(lid_safe_badge_label(&local), None);
    assert_eq!(
        lid_safe_badge_label(&devbox),
        Some("Lid-safe (devbox)".to_string())
    );
    assert_eq!(
        lid_safe_badge_label(&blank_remote),
        Some("Lid-safe (remote)".to_string())
    );

    let hosts = vec![local, devbox];
    let one_live_plus_stopped = vec![
        Session {
            id: SessionId::new(1),
            title: "local-zsh".into(),
            host_id: HostId::new("local"),
            working_directory: None,
            status: SessionStatus::Running,
            indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
            error_message: None,
            buddy_id: BuddyId::new(1),
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        },
        Session {
            id: SessionId::new(2),
            title: "claude-devbox-1".into(),
            host_id: HostId::new("devbox"),
            working_directory: None,
            status: SessionStatus::Running,
            indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
            error_message: None,
            buddy_id: BuddyId::new(2),
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        },
        Session {
            id: SessionId::new(3),
            title: "stopped-devbox".into(),
            host_id: HostId::new("devbox"),
            working_directory: None,
            status: SessionStatus::Stopped,
            indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
            error_message: None,
            buddy_id: BuddyId::new(3),
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        },
        Session {
            id: SessionId::new(4),
            title: "errored-devbox".into(),
            host_id: HostId::new("devbox"),
            working_directory: None,
            status: SessionStatus::Error,
            indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
            error_message: None,
            buddy_id: BuddyId::new(4),
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        },
    ];

    let sim = SimPowerAssertion::new(PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: false,
    });
    let mut controller = KeepAliveController::new(sim);
    controller.refresh_environment()?;
    controller.enable()?;

    let singular = controller.summary(&hosts, &one_live_plus_stopped);
    assert_eq!(singular.remote_lid_safe_sessions, 1);
    assert_eq!(singular.remote_lid_safe_hosts, vec!["devbox".to_string()]);
    assert_eq!(
        singular.remote_persistence_note,
        "1 active remote Session on devbox stays alive even when the laptop lid closes."
    );

    let mut two_live = one_live_plus_stopped;
    two_live.push(Session {
        id: SessionId::new(5),
        title: "codex-devbox-2".into(),
        host_id: HostId::new("devbox"),
        working_directory: None,
        status: SessionStatus::NeedsAttention,
        indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
        error_message: None,
        buddy_id: BuddyId::new(5),
        linked_ticket_id: None,
        unread_attention: true,
        telemetry: SessionTelemetry::default(),
        detected_agent: DetectedAgentKind::Shell,
        agent_session_id: None,
        agent_profile: None,
        folder_id: None,
        external_app: None,
        adopted_prior_title: None,
        webview: None,
        built_in_webview: None,
        user_named: false,
        is_helper: false,
        pty_exited: false,
    });

    let plural = controller.summary(&hosts, &two_live);
    assert_eq!(plural.remote_lid_safe_sessions, 2);
    assert_eq!(plural.remote_lid_safe_hosts, vec!["devbox".to_string()]);
    assert_eq!(
        plural.remote_persistence_note,
        "2 active remote Sessions on devbox stay alive even when the laptop lid closes."
    );

    let zero_remote_summary = controller.summary(&[], &[]);
    assert_eq!(
        zero_remote_summary.lid_warning,
        "Prevents idle sleep while the lid stays open. Closing the laptop lid still sleeps local Sessions without an external display — dispatch long-running work to a remote SSH Host for lid-safe persistence."
    );
    assert_eq!(
        zero_remote_summary.remote_persistence_note,
        "Remote SSH Host Sessions display a Lid-safe badge and persist independently when the laptop lid closes."
    );

    Ok(())
}

#[test]
fn apply_probed_environment_updates_state_and_reports_changes() {
    let sim = SimPowerAssertion::new(PowerEnvironment::default());
    let mut controller = KeepAliveController::new(sim);
    assert!(!controller.apply_probed_environment(PowerEnvironment::default()));

    let ac_with_display = PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    };
    assert!(controller.apply_probed_environment(ac_with_display));
    assert_eq!(controller.environment(), ac_with_display);
    assert!(!controller.apply_probed_environment(ac_with_display));
}

#[test]
fn power_source_and_clamshell_behavior_expose_stable_wire_names() {
    assert_eq!(PowerSource::Ac.as_str(), "ac");
    assert_eq!(PowerSource::Battery.as_str(), "battery");
    assert_eq!(PowerSource::Ups.as_str(), "ups");
    assert_eq!(PowerSource::Unknown.as_str(), "unknown");

    assert_eq!(
        ClamshellBehavior::IdleSleepAllowed.as_str(),
        "idle_sleep_allowed"
    );
    assert_eq!(
        ClamshellBehavior::AppleClamshellSupported.as_str(),
        "apple_clamshell_supported"
    );
    assert_eq!(
        ClamshellBehavior::IdleOnlyAcNoExternalDisplay.as_str(),
        "idle_only_ac_no_external_display"
    );
    assert_eq!(
        ClamshellBehavior::IdleOnlyOnBattery.as_str(),
        "idle_only_on_battery"
    );
    assert_eq!(
        ClamshellBehavior::IdleOnlyUnknownPower.as_str(),
        "idle_only_unknown_power"
    );
}
