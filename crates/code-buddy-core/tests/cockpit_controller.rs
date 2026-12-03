use code_buddy_core::{
    Artifact, ArtifactId, ArtifactTarget, BuddySpecies, CockpitController, CoreError, Host, HostId,
    HostKind, KeepAliveState, PanelSlot, RightDrawerTab, SessionId, SessionStatus, Ticket,
    TicketId, TicketState,
};

/// Builds a local `Host` fixture for controller unit tests.
fn local_host() -> Host {
    Host::local(HostId::new("local"), "Local")
}

#[test]
fn new_controller_registers_local_host_and_four_core_panels() {
    let controller = CockpitController::new(local_host());

    assert_eq!(controller.hosts().len(), 1);
    assert_eq!(controller.hosts()[0].id, HostId::new("local"));
    assert_eq!(controller.hosts()[0].kind, HostKind::Local);
    assert!(!controller.hosts()[0].is_lid_safe);
    assert!(controller.sessions().is_empty());
    assert_eq!(controller.active_session_id(), None);
    assert!(controller.is_panel_visible(PanelSlot::Sidebar));
    assert!(controller.is_panel_visible(PanelSlot::BuddiesSliver));
    assert!(controller.is_panel_visible(PanelSlot::Terminal));
    assert!(controller.is_panel_visible(PanelSlot::Tickets));
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));
    assert_eq!(controller.keep_alive(), &KeepAliveState::default());
}

#[test]
fn create_session_assigns_buddy_focuses_it_and_rejects_unknown_host() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());

    let err = controller.create_session(&HostId::new("devbox"), "shell".into(), None);
    assert_eq!(err, Err(CoreError::UnknownHost(HostId::new("devbox"))));
    assert!(controller.sessions().is_empty());

    let empty_title_err = controller.create_session(&HostId::new("local"), "   ".into(), None);
    assert_eq!(empty_title_err, Err(CoreError::EmptySessionTitle));
    assert!(controller.sessions().is_empty());

    let first_id = controller.create_session(
        &HostId::new("local"),
        "zsh".into(),
        Some("/home/user".into()),
    )?;
    assert_eq!(controller.active_session_id(), Some(first_id));
    assert_eq!(controller.sessions().len(), 1);
    assert_eq!(controller.sessions()[0].status, SessionStatus::Running);
    assert_eq!(
        controller.sessions()[0].working_directory.as_deref(),
        Some("/home/user")
    );
    assert_eq!(controller.buddies().len(), 1);
    assert_eq!(controller.buddies()[0].session_id, first_id);
    assert_eq!(controller.buddies()[0].species, BuddySpecies::Mumbo);

    let second_id = controller.create_session(&HostId::new("local"), "claude".into(), None)?;
    assert_eq!(controller.active_session_id(), Some(second_id));
    assert_eq!(controller.buddies().len(), 2);
    assert_eq!(controller.buddies()[1].species, BuddySpecies::Crypto);
    Ok(())
}

#[test]
fn session_keyboard_navigation_supports_one_based_jump_and_wrap_around() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    assert_eq!(controller.focus_next_session(), None);
    assert_eq!(controller.focus_previous_session(), None);

    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;
    assert_eq!(controller.active_session_id(), Some(s3));

    assert_eq!(
        controller.focus_session_by_number(0),
        Err(CoreError::SessionIndexOutOfRange { index: 0, count: 3 })
    );
    assert_eq!(
        controller.focus_session_by_number(4),
        Err(CoreError::SessionIndexOutOfRange { index: 4, count: 3 })
    );
    assert_eq!(controller.active_session_id(), Some(s3));

    assert_eq!(controller.focus_session_by_number(1)?, s1);
    assert_eq!(controller.active_session_id(), Some(s1));

    assert_eq!(controller.focus_previous_session(), Some(s3));
    assert_eq!(controller.active_session_id(), Some(s3));

    assert_eq!(controller.focus_next_session(), Some(s1));
    assert_eq!(controller.focus_next_session(), Some(s2));
    assert_eq!(controller.active_session_id(), Some(s2));
    Ok(())
}

#[test]
fn close_session_updates_active_focus_and_removes_buddy() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;
    controller.focus_session(s2)?;

    controller.close_session(s2)?;
    assert_eq!(controller.sessions().len(), 2);
    assert_eq!(controller.buddies().len(), 2);
    assert_eq!(controller.active_session_id(), Some(s3));

    controller.close_session(s3)?;
    assert_eq!(controller.active_session_id(), Some(s1));

    controller.close_session(s1)?;
    assert_eq!(controller.active_session_id(), None);
    assert!(controller.buddies().is_empty());

    assert_eq!(
        controller.close_session(s1),
        Err(CoreError::UnknownSession(s1))
    );
    Ok(())
}

#[test]
fn attention_status_tracks_unread_and_cycles_on_jump() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;
    controller.focus_session(s1)?;

    controller.set_session_status(s2, SessionStatus::NeedsAttention)?;
    controller.set_session_status(s3, SessionStatus::NeedsAttention)?;
    assert_eq!(controller.unread_attention_count(), 2);

    assert_eq!(controller.focus_next_attention_session(), Some(s2));
    assert_eq!(controller.active_session_id(), Some(s2));
    assert_eq!(controller.unread_attention_count(), 1);

    assert_eq!(controller.focus_next_attention_session(), Some(s3));
    assert_eq!(controller.active_session_id(), Some(s3));
    assert_eq!(controller.unread_attention_count(), 0);
    Ok(())
}

#[test]
fn right_tickets_panel_toggles_visibility_and_glossary_types_construct_cleanly()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    assert!(controller.is_panel_visible(PanelSlot::Tickets));

    let now_visible = controller.toggle_panel(PanelSlot::Tickets)?;
    assert!(!now_visible);
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));

    let now_visible_again = controller.toggle_panel(PanelSlot::Tickets)?;
    assert!(now_visible_again);

    let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");
    assert!(remote_host.is_lid_safe);

    let ticket = Ticket {
        id: TicketId::new("constdecimalserrno/code-buddy#11"),
        number: 11,
        repository: "constdecimalserrno/code-buddy".into(),
        title: "Build: Runnable GPUI 4-panel shell".into(),
        state: TicketState::Active,
        linked_session_id: None,
    };
    let artifact = Artifact {
        id: ArtifactId::new("artifact-1"),
        title: "Architecture diagram".into(),
        target: ArtifactTarget::LocalHtmlFile("/tmp/diagram.html".into()),
    };
    assert_eq!(ticket.number, 11);
    assert_eq!(artifact.title, "Architecture diagram");
    Ok(())
}

#[test]
fn right_drawer_tabs_are_mutually_exclusive_and_toggle_remembers_last_active_tab()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Tickets)
    );
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Tickets);

    assert!(controller.set_panel_visible(PanelSlot::Artifact, true)?);
    assert!(controller.is_panel_visible(PanelSlot::Artifact));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Artifact)
    );
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Artifact);

    assert_eq!(controller.toggle_right_drawer()?, None);
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));
    assert_eq!(controller.active_right_drawer_tab(), None);
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Artifact);

    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Artifact)
    );
    assert!(controller.is_panel_visible(PanelSlot::Artifact));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));

    controller.select_right_drawer_tab(RightDrawerTab::Tickets)?;
    assert!(controller.is_panel_visible(PanelSlot::Tickets));
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Tickets)
    );
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Tickets);

    assert_eq!(controller.toggle_right_drawer()?, None);
    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Tickets)
    );

    assert!(controller.toggle_panel(PanelSlot::Artifact)?);
    assert!(controller.is_panel_visible(PanelSlot::Artifact));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));

    assert!(!controller.toggle_panel(PanelSlot::Artifact)?);
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Artifact);

    assert!(controller.toggle_panel(PanelSlot::Tickets)?);
    assert!(controller.is_panel_visible(PanelSlot::Tickets));
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));
    assert_eq!(controller.last_right_drawer_tab(), RightDrawerTab::Tickets);
    Ok(())
}

#[test]
fn sidebar_and_terminal_panels_cannot_be_hidden() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    assert!(controller.is_panel_visible(PanelSlot::Sidebar));
    assert!(controller.is_panel_visible(PanelSlot::Terminal));

    let hide_sidebar = controller.set_panel_visible(PanelSlot::Sidebar, false);
    assert_eq!(
        hide_sidebar,
        Err(CoreError::backend(
            "set panel visibility",
            "Left Sessions Sidebar cannot be hidden",
        ))
    );
    assert!(controller.is_panel_visible(PanelSlot::Sidebar));

    let toggle_sidebar = controller.toggle_panel(PanelSlot::Sidebar);
    assert_eq!(
        toggle_sidebar,
        Err(CoreError::backend(
            "set panel visibility",
            "Left Sessions Sidebar cannot be hidden",
        ))
    );
    assert!(controller.is_panel_visible(PanelSlot::Sidebar));
    assert!(controller.set_panel_visible(PanelSlot::Sidebar, true)?);

    let hide_terminal = controller.set_panel_visible(PanelSlot::Terminal, false);
    assert_eq!(
        hide_terminal,
        Err(CoreError::backend(
            "set panel visibility",
            "center Terminal Panel cannot be hidden",
        ))
    );
    assert!(controller.is_panel_visible(PanelSlot::Terminal));
    Ok(())
}

#[test]
fn reorder_session_moves_items_clamps_bounds_preserves_focus_and_follows_navigation()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let missing = SessionId::new(999);
    assert_eq!(
        controller.reorder_session(missing, 0),
        Err(CoreError::UnknownSession(missing))
    );

    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    assert!(!controller.reorder_session(s1, 0)?);
    assert!(!controller.reorder_session(s1, 99)?);

    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;
    let s4 = controller.create_session(&HostId::new("local"), "four".into(), None)?;
    controller.focus_session(s2)?;

    assert_eq!(
        controller.reorder_session(missing, 2),
        Err(CoreError::UnknownSession(missing))
    );
    assert_eq!(
        controller
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s1, s2, s3, s4]
    );

    assert!(controller.reorder_session(s3, 0)?);
    assert_eq!(
        controller
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s3, s1, s2, s4]
    );
    assert_eq!(
        controller
            .buddies()
            .iter()
            .map(|b| b.session_id)
            .collect::<Vec<_>>(),
        vec![s3, s1, s2, s4]
    );
    assert_eq!(controller.active_session_id(), Some(s2));

    assert!(!controller.reorder_session(s3, 0)?);

    assert!(controller.reorder_session(s3, usize::MAX)?);
    assert_eq!(
        controller
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s1, s2, s4, s3]
    );
    assert_eq!(
        controller
            .buddies()
            .iter()
            .map(|b| b.session_id)
            .collect::<Vec<_>>(),
        vec![s1, s2, s4, s3]
    );

    assert!(controller.reorder_session(s2, 3)?);
    assert_eq!(
        controller
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s1, s4, s3, s2]
    );
    assert_eq!(controller.active_session_id(), Some(s2));

    assert_eq!(controller.focus_next_session(), Some(s1));
    assert_eq!(controller.focus_next_session(), Some(s4));
    assert_eq!(controller.focus_previous_session(), Some(s1));
    assert_eq!(controller.focus_previous_session(), Some(s2));
    assert_eq!(controller.focus_session_by_number(2)?, s4);
    assert_eq!(controller.active_session_id(), Some(s4));
    Ok(())
}

#[test]
fn unregister_host_removes_empty_remote_host_and_rejects_local_unknown_or_busy()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let devbox_id = HostId::new("devbox");
    controller.register_host(Host::remote_ssh(devbox_id.clone(), "Dev Box", "devbox"))?;

    assert_eq!(
        controller.unregister_host(&HostId::new("unknown")),
        Err(CoreError::UnknownHost(HostId::new("unknown")))
    );
    assert!(matches!(
        controller.unregister_host(&HostId::new("local")),
        Err(CoreError::BackendFailure { context, .. }) if context == "unregister host"
    ));

    let remote_session = controller.create_session(&devbox_id, "remote".into(), None)?;
    assert!(matches!(
        controller.unregister_host(&devbox_id),
        Err(CoreError::BackendFailure { context, .. }) if context == "unregister host"
    ));

    controller.close_session(remote_session)?;
    let removed = controller.unregister_host(&devbox_id)?;
    assert_eq!(removed.id, devbox_id);
    assert_eq!(controller.hosts().len(), 1);
    assert_eq!(controller.hosts()[0].id, HostId::new("local"));
    Ok(())
}
