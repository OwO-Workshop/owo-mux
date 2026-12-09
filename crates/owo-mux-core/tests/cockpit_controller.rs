use owo_mux_core::{
    Artifact, ArtifactId, ArtifactTarget, BuddySpecies, CockpitController, CoreError,
    ExternalAppTarget, Host, HostId, HostKind, KeepAliveState, OwOUiSurface, OwOUiWebViewTarget,
    PanelSlot, RightDrawerTab, SessionId, SessionStatus, Ticket, TicketId, TicketState,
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
    assert_eq!(controller.buddies()[0].species, BuddySpecies::Pincer);

    let second_id = controller.create_session(&HostId::new("local"), "claude".into(), None)?;
    assert_eq!(controller.active_session_id(), Some(second_id));
    assert_eq!(controller.buddies().len(), 2);
    assert_eq!(controller.buddies()[1].species, BuddySpecies::OwoBot);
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
fn session_cycling_skips_helper_sessions_and_never_focuses_helper_only() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let helper_only = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper_only, true)?;
    assert_eq!(controller.focus_next_session(), None);
    assert_eq!(controller.focus_previous_session(), None);

    let mut controller = CockpitController::new(local_host());
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let helper = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper, true)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;

    controller.focus_session(s1)?;
    assert_eq!(controller.focus_next_session(), Some(s2));
    assert_eq!(controller.focus_next_session(), Some(s1));
    assert_eq!(controller.focus_previous_session(), Some(s2));
    assert_eq!(controller.focus_previous_session(), Some(s1));

    controller.focus_session(helper)?;
    assert_eq!(controller.focus_next_session(), Some(s2));
    controller.focus_session(helper)?;
    assert_eq!(controller.focus_previous_session(), Some(s1));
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
        id: TicketId::new("owo-workshop/owo-mux#11"),
        number: 11,
        repository: "owo-workshop/owo-mux".into(),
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

#[test]
fn folder_crud_validates_names_avoids_id_collisions_and_ungroups_without_closing_sessions()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local_id = HostId::new("local");
    let s1 = controller.create_session(&local_id, "api".into(), None)?;
    let s2 = controller.create_session(&local_id, "web".into(), None)?;

    assert!(controller.folders().is_empty());
    assert_eq!(
        controller.create_folder("   "),
        Err(CoreError::EmptyFolderName)
    );

    let f1 = controller.create_folder("  Backend  ")?;
    assert_eq!(f1.id, "folder-1");
    assert_eq!(f1.name, "Backend");
    assert!(!f1.collapsed);

    let f2 = controller.create_folder("Frontend")?;
    assert_eq!(f2.id, "folder-2");

    assert_eq!(
        controller.rename_folder(&f1.id, "   "),
        Err(CoreError::EmptyFolderName)
    );
    assert_eq!(
        controller.rename_folder("folder-999", "Ops"),
        Err(CoreError::UnknownFolder("folder-999".into()))
    );
    controller.rename_folder(&f1.id, "  Core Services  ")?;
    assert_eq!(
        controller.folder(&f1.id).map(|f| f.name.as_str()),
        Some("Core Services")
    );

    assert!(controller.toggle_folder_collapsed(&f1.id)?);
    assert!(controller.folder(&f1.id).is_some_and(|f| f.collapsed));
    assert!(!controller.toggle_folder_collapsed(&f1.id)?);
    assert!(!controller.set_folder_collapsed(&f1.id, false)?);
    assert!(controller.set_folder_collapsed(&f1.id, true)?);
    assert_eq!(
        controller.set_folder_collapsed("folder-missing", false),
        Err(CoreError::UnknownFolder("folder-missing".into()))
    );

    assert_eq!(
        controller.set_session_folder(SessionId::new(999), Some(&f1.id)),
        Err(CoreError::UnknownSession(SessionId::new(999)))
    );
    assert_eq!(
        controller.set_session_folder(s1, Some("folder-missing")),
        Err(CoreError::UnknownFolder("folder-missing".into()))
    );
    assert!(controller.set_session_folder(s1, Some(&f1.id))?);
    assert!(!controller.set_session_folder(s1, Some(&f1.id))?);
    assert!(controller.set_session_folder(s2, Some(&f1.id))?);
    assert_eq!(
        controller.session(s1).and_then(|s| s.folder_id.as_deref()),
        Some(f1.id.as_str())
    );
    assert_eq!(
        controller.session(s2).and_then(|s| s.folder_id.as_deref()),
        Some(f1.id.as_str())
    );

    let ungrouped_count = controller.delete_folder(&f1.id)?;
    assert_eq!(ungrouped_count, 2);
    assert!(controller.folder(&f1.id).is_none());
    assert_eq!(controller.sessions().len(), 2);
    assert_eq!(
        controller.session(s1).and_then(|s| s.folder_id.as_deref()),
        None
    );
    assert_eq!(
        controller.session(s2).and_then(|s| s.folder_id.as_deref()),
        None
    );
    assert_eq!(
        controller.delete_folder(&f1.id),
        Err(CoreError::UnknownFolder(f1.id.clone()))
    );

    controller.restore_folders(vec![
        owo_mux_core::SessionFolder {
            id: "folder-5".into(),
            name: "Restored".into(),
            collapsed: true,
        },
        owo_mux_core::SessionFolder {
            id: "custom-group".into(),
            name: "Custom".into(),
            collapsed: false,
        },
    ]);
    let f_next = controller.create_folder("Next")?;
    assert_eq!(f_next.id, "folder-6");
    Ok(())
}

#[test]
fn group_sessions_into_folder_creates_expanded_folder_groups_in_order_and_rejects_invalid_inputs()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local_id = HostId::new("local");
    let s1 = controller.create_session(&local_id, "one".into(), None)?;
    let s2 = controller.create_session(&local_id, "two".into(), None)?;
    let s3 = controller.create_session(&local_id, "three".into(), None)?;

    assert_eq!(
        controller.group_sessions_into_folder(s1, s1, "Self"),
        Err(CoreError::CannotGroupSameSession(s1))
    );
    assert_eq!(
        controller.group_sessions_into_folder(SessionId::new(99), s1, "Bad"),
        Err(CoreError::UnknownSession(SessionId::new(99)))
    );
    assert_eq!(
        controller.group_sessions_into_folder(s1, SessionId::new(99), "Bad"),
        Err(CoreError::UnknownSession(SessionId::new(99)))
    );
    assert_eq!(
        controller.group_sessions_into_folder(s3, s1, "   "),
        Err(CoreError::EmptyFolderName)
    );
    assert!(controller.folders().is_empty());

    let folder = controller.group_sessions_into_folder(s3, s1, "Agents")?;
    assert_eq!(folder.name, "Agents");
    assert!(!folder.collapsed);
    assert_eq!(
        controller.session(s1).and_then(|s| s.folder_id.as_deref()),
        Some(folder.id.as_str())
    );
    assert_eq!(
        controller.session(s3).and_then(|s| s.folder_id.as_deref()),
        Some(folder.id.as_str())
    );
    assert_eq!(
        controller.session(s2).and_then(|s| s.folder_id.as_deref()),
        None
    );
    assert_eq!(
        controller
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s1, s3, s2]
    );
    assert_eq!(
        controller
            .buddies()
            .iter()
            .map(|b| b.session_id)
            .collect::<Vec<_>>(),
        vec![s1, s3, s2]
    );

    assert!(controller.set_session_folder(s3, None)?);
    assert_eq!(
        controller.session(s3).and_then(|s| s.folder_id.as_deref()),
        None
    );
    Ok(())
}

#[test]
fn reorder_folder_moves_up_down_clamps_bounds_and_rejects_unknown_folders() -> Result<(), CoreError>
{
    let mut controller = CockpitController::new(local_host());
    let local_id = HostId::new("local");

    assert_eq!(
        controller.reorder_folder("folder-missing", 0),
        Err(CoreError::UnknownFolder("folder-missing".into()))
    );

    let f1 = controller.create_folder("Alpha")?;
    assert!(!controller.reorder_folder(&f1.id, 0)?);
    assert!(!controller.reorder_folder(&f1.id, 99)?);

    let f2 = controller.create_folder("Beta")?;
    let f3 = controller.create_folder("Gamma")?;
    let s1 = controller.create_session(&local_id, "api".into(), None)?;
    let s2 = controller.create_session(&local_id, "web".into(), None)?;
    controller.set_session_folder(s1, Some(&f1.id))?;
    controller.set_session_folder(s2, Some(&f3.id))?;
    controller.set_folder_collapsed(&f2.id, true)?;

    assert!(controller.reorder_folder(&f3.id, 0)?);
    assert_eq!(
        controller
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f3.id.as_str(), f1.id.as_str(), f2.id.as_str()]
    );
    assert!(!controller.reorder_folder(&f3.id, 0)?);

    assert!(controller.reorder_folder(&f3.id, usize::MAX)?);
    assert_eq!(
        controller
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f1.id.as_str(), f2.id.as_str(), f3.id.as_str()]
    );

    assert!(controller.reorder_folder(&f1.id, 1)?);
    assert_eq!(
        controller
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f2.id.as_str(), f1.id.as_str(), f3.id.as_str()]
    );

    assert_eq!(
        controller.reorder_folder("folder-999", 1),
        Err(CoreError::UnknownFolder("folder-999".into()))
    );
    assert_eq!(
        controller
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f2.id.as_str(), f1.id.as_str(), f3.id.as_str()]
    );
    assert!(controller.folder(&f2.id).is_some_and(|f| f.collapsed));
    assert_eq!(
        controller.session(s1).and_then(|s| s.folder_id.as_deref()),
        Some(f1.id.as_str())
    );
    assert_eq!(
        controller.session(s2).and_then(|s| s.folder_id.as_deref()),
        Some(f3.id.as_str())
    );
    Ok(())
}

#[test]
fn session_agent_profile_validates_id_and_empty_folders_remain_collapsible_until_explicit_delete()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local_id = HostId::new("local");
    let s1 = controller.create_session(&local_id, "claude #1".into(), Some("/work/a".into()))?;
    let s2 = controller.create_session(&local_id, "codex #2".into(), Some("/work/b".into()))?;

    assert_eq!(
        controller
            .session(s1)
            .and_then(|s| s.agent_profile.as_deref()),
        None
    );
    controller.set_session_agent_profile(s1, Some("claude".into()))?;
    controller.set_session_agent_profile(s2, Some("my-custom_agent.v2".into()))?;
    assert_eq!(
        controller
            .session(s1)
            .and_then(|s| s.agent_profile.as_deref()),
        Some("claude")
    );
    assert_eq!(
        controller
            .session(s2)
            .and_then(|s| s.agent_profile.as_deref()),
        Some("my-custom_agent.v2")
    );

    for bad_id in ["", "   ", "../evil", "-flag", "bad\nagent", "a/b"] {
        let err = controller.set_session_agent_profile(s1, Some(bad_id.into()));
        assert!(matches!(err, Err(CoreError::InvalidConfig { .. })));
    }
    assert_eq!(
        controller
            .session(s1)
            .and_then(|s| s.agent_profile.as_deref()),
        Some("claude")
    );
    assert_eq!(
        controller.set_session_agent_profile(SessionId::new(999), Some("claude".into())),
        Err(CoreError::UnknownSession(SessionId::new(999)))
    );

    let folder = controller.group_sessions_into_folder(s2, s1, "Active Agents")?;
    assert_eq!(controller.folders().len(), 1);
    assert_eq!(
        controller.rename_folder(&folder.id, "\u{0000}\u{001b}\n"),
        Err(CoreError::EmptyFolderName)
    );
    controller.rename_folder(&folder.id, "  Core\tAgents  ")?;
    assert_eq!(
        controller.folder(&folder.id).map(|f| f.name.as_str()),
        Some("Core Agents")
    );
    let padded_after_ctrl = format!("\u{0000}{}Work", " ".repeat(70));
    controller.rename_folder(&folder.id, padded_after_ctrl)?;
    assert_eq!(
        controller.folder(&folder.id).map(|f| f.name.as_str()),
        Some("Work")
    );

    assert!(controller.toggle_folder_collapsed(&folder.id)?);
    assert!(controller.folder(&folder.id).is_some_and(|f| f.collapsed));
    assert!(!controller.toggle_folder_collapsed(&folder.id)?);

    assert!(controller.set_session_folder(s1, None)?);
    assert_eq!(controller.folders().len(), 1);
    assert!(controller.set_session_folder(s2, None)?);
    assert!(controller.folders().is_empty());
    assert!(controller.folder(&folder.id).is_none());
    assert_eq!(controller.sessions().len(), 2);

    let f2 = controller.group_sessions_into_folder(s2, s1, "Release")?;
    assert_eq!(controller.delete_folder(&f2.id)?, 2);
    assert!(controller.folders().is_empty());
    assert_eq!(controller.sessions().len(), 2);
    assert_eq!(
        controller.session(s1).and_then(|s| s.folder_id.as_deref()),
        None
    );
    assert_eq!(
        controller.session(s2).and_then(|s| s.folder_id.as_deref()),
        None
    );

    let f3 = controller.create_folder("Auto Pruned")?;
    assert_eq!(controller.folders().len(), 1);
    assert!(controller.set_session_folder(s2, Some(&f3.id))?);
    controller.close_session(s2)?;
    assert!(controller.folders().is_empty());
    assert!(controller.folder(&f3.id).is_none());
    Ok(())
}

#[test]
fn empty_folders_auto_prune_on_close_move_and_explicit_prune() -> Result<(), CoreError> {
    let local_id = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "Local"));
    let s1 = controller.create_session(&local_id, "s1".into(), None)?;
    let s2 = controller.create_session(&local_id, "s2".into(), None)?;
    let s3 = controller.create_session(&local_id, "s3".into(), None)?;

    let f_a = controller.create_folder("Alpha")?;
    let f_b = controller.create_folder("Beta")?;
    let f_empty = controller.create_folder("Stale Empty")?;

    // Assigning sessions from root into folders does not prematurely prune newly created folders.
    assert!(controller.set_session_folder(s1, Some(&f_a.id))?);
    assert!(controller.set_session_folder(s2, Some(&f_a.id))?);
    assert!(controller.set_session_folder(s3, Some(&f_b.id))?);
    assert_eq!(controller.folders().len(), 3);

    // Explicit prune removes only folders with zero sessions.
    assert_eq!(controller.prune_empty_folders(), 1);
    assert!(controller.folder(&f_empty.id).is_none());
    assert_eq!(controller.folders().len(), 2);

    // Moving the last session out of Beta into Alpha prunes Beta while keeping Alpha.
    assert!(controller.set_session_folder(s3, Some(&f_a.id))?);
    assert!(controller.folder(&f_b.id).is_none());
    assert!(controller.folder(&f_a.id).is_some());

    // Closing sessions inside Alpha keeps Alpha until the final session closes.
    controller.close_session(s1)?;
    assert!(controller.folder(&f_a.id).is_some());
    controller.close_session(s2)?;
    assert!(controller.folder(&f_a.id).is_some());
    controller.close_session(s3)?;
    assert!(controller.folders().is_empty());
    assert_eq!(controller.prune_empty_folders(), 0);
    Ok(())
}

#[test]
fn controller_debug_mode_defaults_off_tracks_transitions_and_gates_timers() {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    assert!(!controller.debug_mode());
    assert_eq!(controller.debug_timer_deadline_ms(1_000, 16), None);

    assert!(!controller.set_debug_mode(false));
    assert!(!controller.debug_mode());

    assert!(controller.set_debug_mode(true));
    assert!(controller.debug_mode());
    assert_eq!(controller.debug_timer_deadline_ms(1_000, 16), Some(1_016));
    assert_eq!(controller.debug_timer_deadline_ms(1_000, 0), None);

    assert!(!controller.set_debug_mode(true));
    assert!(controller.debug_mode());

    assert!(controller.set_debug_mode(false));
    assert!(!controller.debug_mode());
    assert_eq!(controller.debug_timer_deadline_ms(2_000, 16), None);
}

#[test]
fn external_app_target_validation_rejects_empty_control_chars_and_shell_metacharacters() {
    assert!(ExternalAppTarget::new(None, None, None, None).is_err());
    assert!(ExternalAppTarget::new(None, None, Some(0), None).is_err());
    assert!(ExternalAppTarget::new(Some("".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(Some("   ".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(Some("-b".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(Some("com.example;rm".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(Some("com.example\napp".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(Some("com.example app".into()), None, None, None).is_err());
    assert!(ExternalAppTarget::new(None, Some("App$(whoami)".into()), None, None).is_err());
    assert!(ExternalAppTarget::new(None, Some("App|cat".into()), None, None).is_err());
    assert!(ExternalAppTarget::new(None, Some("-flag".into()), None, None).is_err());
    assert!(ExternalAppTarget::new(None, Some("Bad/Name".into()), None, None).is_err());
    assert!(
        ExternalAppTarget::new(
            Some("com.example.tool".into()),
            None,
            None,
            Some("bad\u{0007}bell".into()),
        )
        .is_err()
    );

    let valid = ExternalAppTarget::new(
        Some(" com.example.monitor ".into()),
        Some(" Render Monitor ".into()),
        Some(4242),
        Some("  idle · 60 fps  ".into()),
    );
    assert_eq!(
        valid,
        Ok(ExternalAppTarget {
            bundle_id: Some("com.example.monitor".into()),
            app_name: Some("Render Monitor".into()),
            pid: Some(4242),
            surface: None,
            subtitle: Some("idle · 60 fps".into()),
            window_key: None,
        })
    );
}

#[test]
fn external_app_surface_target_validation_and_mutual_exclusion() -> Result<(), CoreError> {
    use owo_mux_core::{OwOUiSurface, OwOUiWebViewTarget};

    for surface in OwOUiSurface::ALL {
        let parsed = ExternalAppTarget::parse_surface(surface.as_str())?;
        assert_eq!(parsed, OwOUiWebViewTarget::new(surface, None)?);
        assert_eq!(
            ExternalAppTarget::format_surface_spec(&parsed),
            surface.as_str()
        );
        let target = ExternalAppTarget::from_surface(parsed.clone(), None)?;
        assert!(target.is_headless_surface());
        assert_eq!(target.validated()?, target);
    }

    let with_path = ExternalAppTarget::parse_surface("print/jobs/queue_1-a")?;
    assert_eq!(
        with_path,
        OwOUiWebViewTarget::new(OwOUiSurface::Print, Some("jobs/queue_1-a"))?
    );
    assert_eq!(
        ExternalAppTarget::format_surface_spec(&with_path),
        "print/jobs/queue_1-a"
    );

    for bad in [
        "",
        "   ",
        "unknown",
        "unknown/jobs",
        "print/",
        "print/ ",
        "print /jobs",
        "print/../secret",
        "print/jobs/../other",
        "print/jobs?foo=bar",
        "print/jobs#frag",
        "print/jobs\nnext",
        "print\u{0007}",
    ] {
        assert!(
            ExternalAppTarget::parse_surface(bad).is_err(),
            "expected `{bad}` to be rejected"
        );
    }

    assert!(
        ExternalAppTarget::new_with_surface(
            Some("com.example.tool".into()),
            None,
            None,
            Some(with_path.clone()),
            None,
        )
        .is_err()
    );
    assert!(
        ExternalAppTarget::new_with_surface(
            None,
            Some("Tool".into()),
            None,
            Some(with_path.clone()),
            None,
        )
        .is_err()
    );
    assert!(
        ExternalAppTarget::new_with_surface(None, None, Some(4242), Some(with_path), None).is_err()
    );
    Ok(())
}

#[test]
fn register_external_app_session_upserts_by_surface_and_title_for_multi_instance_daemons()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");
    let terminal_id = controller.create_session(&local, "Main Shell".into(), None)?;

    let print_jobs = ExternalAppTarget::parse_surface("print/jobs")?;
    let print_queue = ExternalAppTarget::parse_surface("print/queue")?;

    let printer_a = controller.register_external_app_session(
        &local,
        "Bambu X1C".into(),
        ExternalAppTarget::from_surface(print_jobs.clone(), None)?,
        Some("Printers"),
    )?;
    let printer_b = controller.register_external_app_session(
        &local,
        "Prusa MK4".into(),
        ExternalAppTarget::from_surface(print_jobs.clone(), None)?,
        Some("Printers"),
    )?;
    assert_ne!(printer_a, printer_b);
    assert_eq!(controller.active_session_id(), Some(terminal_id));

    let upserted_a = controller.register_external_app_session(
        &local,
        "bambu x1c".into(),
        ExternalAppTarget::from_surface(print_jobs, Some("Layer 12/200".into()))?,
        Some("Printers"),
    )?;
    assert_eq!(upserted_a, printer_a);
    assert_eq!(
        controller
            .session(printer_a)
            .and_then(|s| s.external_app.as_ref())
            .and_then(|t| t.subtitle.as_deref()),
        Some("Layer 12/200")
    );

    let printer_a_queue = controller.register_external_app_session(
        &local,
        "Bambu X1C".into(),
        ExternalAppTarget::from_surface(print_queue, None)?,
        Some("Printers"),
    )?;
    assert_ne!(printer_a_queue, printer_a);
    assert_eq!(controller.sessions().len(), 4);
    Ok(())
}

#[test]
fn register_external_app_session_upserts_by_pid_bundle_id_and_app_name_with_folder_and_status()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");
    let terminal_id = controller.create_session(&local, "Main Shell".into(), None)?;
    assert_eq!(controller.active_session_id(), Some(terminal_id));

    let ext_id = controller.register_external_app_session(
        &local,
        "Render Monitor".into(),
        ExternalAppTarget::new(
            Some("com.example.render".into()),
            Some("Render Monitor".into()),
            Some(9001),
            None,
        )?,
        Some("Companions"),
    )?;
    assert_ne!(ext_id, terminal_id);
    assert_eq!(controller.active_session_id(), Some(terminal_id));
    assert_eq!(controller.folders().len(), 1);
    assert_eq!(controller.folders()[0].name, "Companions");
    assert!(controller.buddy_for_session(ext_id).is_some());

    let same_by_pid = controller.register_external_app_session(
        &local,
        "Render Monitor v2".into(),
        ExternalAppTarget::new(None, None, Some(9001), None)?,
        None,
    )?;
    assert_eq!(same_by_pid, ext_id);
    assert_eq!(
        controller.session(ext_id).map(|s| s.title.as_str()),
        Some("Render Monitor v2")
    );
    assert_eq!(
        controller
            .session(ext_id)
            .and_then(|s| s.external_app.as_ref())
            .and_then(|t| t.bundle_id.as_deref()),
        Some("com.example.render")
    );

    let same_by_bundle = controller.register_external_app_session(
        &local,
        "Render Monitor Restarted".into(),
        ExternalAppTarget::new(Some("com.example.render".into()), None, Some(9002), None)?,
        Some("companions"),
    )?;
    assert_eq!(same_by_bundle, ext_id);
    assert_eq!(controller.folders().len(), 1);
    assert_eq!(
        controller
            .session(ext_id)
            .and_then(|s| s.external_app.as_ref())
            .and_then(|t| t.pid),
        Some(9002)
    );

    let app_name_only_id = controller.register_external_app_session(
        &local,
        "Build Watcher".into(),
        ExternalAppTarget::new(None, Some("Build Watcher".into()), None, None)?,
        None,
    )?;
    let same_by_app_name = controller.register_external_app_session(
        &local,
        "Build Watcher Updated".into(),
        ExternalAppTarget::new(None, Some("build watcher".into()), None, None)?,
        None,
    )?;
    assert_eq!(same_by_app_name, app_name_only_id);
    assert_eq!(controller.sessions().len(), 3);

    controller.set_session_status(ext_id, SessionStatus::NeedsAttention)?;
    controller.set_session_subtitle(ext_id, Some("Waiting for approval"))?;
    let ext_session = controller
        .session(ext_id)
        .ok_or(CoreError::UnknownSession(ext_id))?;
    assert_eq!(ext_session.status, SessionStatus::NeedsAttention);
    assert!(ext_session.unread_attention);
    assert_eq!(
        ext_session
            .external_app
            .as_ref()
            .and_then(|t| t.subtitle.as_deref()),
        Some("Waiting for approval")
    );

    controller.set_session_status(ext_id, SessionStatus::Error)?;
    let ext_err = controller
        .session(ext_id)
        .ok_or(CoreError::UnknownSession(ext_id))?;
    assert_eq!(ext_err.status, SessionStatus::Error);
    assert!(!ext_err.unread_attention);

    controller.set_session_status(ext_id, SessionStatus::Stopped)?;
    controller.set_session_subtitle(ext_id, Some("   "))?;
    let ext_stopped = controller
        .session(ext_id)
        .ok_or(CoreError::UnknownSession(ext_id))?;
    assert_eq!(ext_stopped.status, SessionStatus::Stopped);
    assert_eq!(
        ext_stopped
            .external_app
            .as_ref()
            .and_then(|t| t.subtitle.as_deref()),
        None
    );
    Ok(())
}

#[test]
fn adopt_and_release_external_app_session_preserves_slot_buddy_folder_and_restores_title()
-> Result<(), CoreError> {
    let local = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    let first = controller.create_session(&local, "Shell Alpha".into(), Some("/work/a".into()))?;
    let second = controller.create_session(&local, "Shell Beta".into(), Some("/work/b".into()))?;
    let third = controller.create_session(&local, "Shell Gamma".into(), None)?;
    let existing_folder = controller.create_folder("Workspace")?;
    controller.set_session_folder(second, Some(&existing_folder.id))?;
    let original_buddy_id = controller
        .session(second)
        .ok_or(CoreError::UnknownSession(second))?
        .buddy_id;
    controller.focus_session(third)?;
    controller.set_session_status(second, SessionStatus::NeedsAttention)?;

    let target_v1 = ExternalAppTarget::new(
        Some("com.example.viewer".into()),
        Some("Viewer".into()),
        Some(4100),
        None,
    )?;
    let adopted_id =
        controller.adopt_external_app_session(second, "Live Viewer".into(), target_v1, None)?;
    assert_eq!(adopted_id, second);
    assert_eq!(controller.sessions().len(), 3);
    assert_eq!(controller.sessions()[1].id, second);
    assert_eq!(controller.active_session_id(), Some(second));

    let adopted = controller
        .session(second)
        .ok_or(CoreError::UnknownSession(second))?;
    assert_eq!(adopted.title, "Live Viewer");
    assert_eq!(adopted.adopted_prior_title.as_deref(), Some("Shell Beta"));
    assert!(adopted.is_external_app());
    assert!(adopted.is_adopted_external_app());
    assert_eq!(adopted.buddy_id, original_buddy_id);
    assert_eq!(
        adopted.folder_id.as_deref(),
        Some(existing_folder.id.as_str())
    );
    assert_eq!(adopted.status, SessionStatus::Running);
    assert!(!adopted.unread_attention);

    let target_v2 = ExternalAppTarget::new(None, Some("Viewer v2".into()), Some(4101), None)?;
    let readopted = controller.adopt_external_app_session(
        second,
        "Live Viewer v2".into(),
        target_v2,
        Some("Companions"),
    )?;
    assert_eq!(readopted, second);
    let after_readopt = controller
        .session(second)
        .ok_or(CoreError::UnknownSession(second))?;
    assert_eq!(
        after_readopt.adopted_prior_title.as_deref(),
        Some("Shell Beta")
    );
    assert_eq!(after_readopt.title, "Live Viewer v2");
    assert_eq!(
        after_readopt.external_app.as_ref().and_then(|ext| ext.pid),
        Some(4101)
    );
    assert_eq!(controller.folders().len(), 2);

    controller.set_session_status(second, SessionStatus::Error)?;
    let released = controller.release_external_app_session(second)?;
    assert!(released.released);
    assert!(!released.closed);
    assert_eq!(released.session_id, second);

    let restored = controller
        .session(second)
        .ok_or(CoreError::UnknownSession(second))?;
    assert_eq!(restored.title, "Shell Beta");
    assert_eq!(restored.adopted_prior_title, None);
    assert!(!restored.is_external_app());
    assert!(!restored.is_adopted_external_app());
    assert_eq!(restored.status, SessionStatus::Running);
    assert!(!restored.unread_attention);
    assert_eq!(controller.sessions()[1].id, second);

    let idempotent = controller.release_external_app_session(second)?;
    assert!(!idempotent.released);
    assert!(!idempotent.closed);
    assert_eq!(controller.sessions().len(), 3);

    let pure_ext = controller.register_external_app_session(
        &local,
        "Standalone Monitor".into(),
        ExternalAppTarget::new(
            Some("com.example.standalone".into()),
            None,
            Some(5200),
            None,
        )?,
        None,
    )?;
    assert_eq!(controller.sessions().len(), 4);
    let closed_pure = controller.release_external_app_session(pure_ext)?;
    assert!(closed_pure.released);
    assert!(closed_pure.closed);
    assert_eq!(controller.session(pure_ext), None);
    assert_eq!(controller.sessions().len(), 3);

    let missing_id = SessionId::new(999);
    let folder_count_before = controller.folders().len();
    assert_eq!(
        controller.adopt_external_app_session(
            missing_id,
            "Missing".into(),
            ExternalAppTarget::new(None, Some("Ghost".into()), None, None)?,
            Some("ShouldNotBeCreated"),
        ),
        Err(CoreError::UnknownSession(missing_id))
    );
    assert_eq!(controller.folders().len(), folder_count_before);
    assert_eq!(
        controller.release_external_app_session(missing_id),
        Err(CoreError::UnknownSession(missing_id))
    );
    assert_eq!(controller.sessions()[0].id, first);
    Ok(())
}

#[test]
fn user_named_session_title_is_immune_to_auto_title_paths_until_cleared() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");
    let shell = controller.create_session(&local, "zsh".into(), None)?;
    assert_eq!(controller.session(shell).map(|s| s.user_named), Some(false));

    assert!(controller.apply_auto_session_title(shell, "claude".into())?);
    assert_eq!(
        controller.session(shell).map(|s| s.title.as_str()),
        Some("claude")
    );

    controller.set_session_title(shell, "My Pick".into())?;
    assert_eq!(controller.session(shell).map(|s| s.user_named), Some(true));
    assert!(!controller.apply_auto_session_title(shell, "codex".into())?);
    assert_eq!(
        controller.session(shell).map(|s| s.title.as_str()),
        Some("My Pick")
    );

    let target = ExternalAppTarget::new(Some("com.example.viewer".into()), None, Some(77), None)?;
    controller.adopt_external_app_session(shell, "Viewer".into(), target, None)?;
    assert_eq!(
        controller.session(shell).map(|s| s.title.as_str()),
        Some("My Pick")
    );
    controller.set_session_title(shell, "Renamed While Adopted".into())?;
    controller.release_external_app_session(shell)?;
    assert_eq!(
        controller.session(shell).map(|s| s.title.as_str()),
        Some("Renamed While Adopted")
    );

    let ext = controller.register_external_app_session(
        &local,
        "Monitor".into(),
        ExternalAppTarget::new(None, None, Some(88), None)?,
        None,
    )?;
    controller.set_session_title(ext, "Pinned Monitor".into())?;
    controller.register_external_app_session(
        &local,
        "Monitor v2".into(),
        ExternalAppTarget::new(None, None, Some(88), None)?,
        None,
    )?;
    assert_eq!(
        controller.session(ext).map(|s| s.title.as_str()),
        Some("Pinned Monitor")
    );

    controller.set_session_user_named(shell, false)?;
    assert!(controller.apply_auto_session_title(shell, "codex".into())?);
    assert_eq!(
        controller.session(shell).map(|s| s.title.as_str()),
        Some("codex")
    );
    Ok(())
}

#[test]
fn open_webview_session_creates_one_session_per_target_and_refocuses_existing()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");
    let shell = controller.create_session(&local, "zsh".into(), None)?;

    let mux = OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?;
    let jobs = OwOUiWebViewTarget::new(OwOUiSurface::Print, Some("jobs"))?;
    let (mux_id, created) = controller.open_webview_session(&local, mux.clone())?;
    assert!(created);
    let (jobs_id, created) = controller.open_webview_session(&local, jobs.clone())?;
    assert!(created);
    assert_ne!(mux_id, jobs_id);
    assert_eq!(controller.sessions().len(), 3);
    assert_eq!(controller.active_session_id(), Some(jobs_id));

    let jobs_session = controller
        .session(jobs_id)
        .ok_or(CoreError::UnknownSession(jobs_id))?;
    assert!(jobs_session.is_webview());
    assert_eq!(jobs_session.webview.as_ref(), Some(&jobs));
    assert_eq!(jobs_session.title, "OwO Print · jobs");
    assert!(!controller.session(shell).is_some_and(|s| s.is_webview()));

    controller.focus_session(shell)?;
    assert_eq!(
        controller.open_webview_session(&local, mux)?,
        (mux_id, false)
    );
    assert_eq!(controller.active_session_id(), Some(mux_id));
    assert_eq!(controller.sessions().len(), 3);

    assert!(
        controller
            .open_webview_session(
                &HostId::new("devbox"),
                OwOUiWebViewTarget::new(OwOUiSurface::Speak, None)?
            )
            .is_err_and(|err| err == CoreError::UnknownHost(HostId::new("devbox")))
    );
    Ok(())
}

#[test]
fn open_built_in_webview_session_is_singleton_per_surface_and_refocuses_existing()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");
    let shell = controller.create_session(&local, "zsh".into(), None)?;

    let (kanban_id, created) = controller
        .open_built_in_webview_session(&local, owo_mux_core::MuxBuiltInSurface::Kanban)?;
    assert!(created);
    let (sysmon_id, created) = controller
        .open_built_in_webview_session(&local, owo_mux_core::MuxBuiltInSurface::SystemMonitor)?;
    assert!(created);
    assert_ne!(kanban_id, sysmon_id);
    assert_eq!(controller.sessions().len(), 3);
    assert_eq!(controller.active_session_id(), Some(sysmon_id));

    let kanban = controller
        .session(kanban_id)
        .ok_or(CoreError::UnknownSession(kanban_id))?;
    assert!(kanban.is_webview());
    assert_eq!(
        kanban.built_in_webview,
        Some(owo_mux_core::MuxBuiltInSurface::Kanban)
    );
    assert_eq!(kanban.webview, None);
    assert_eq!(kanban.title, "Kanban");

    controller.focus_session(shell)?;
    assert_eq!(
        controller
            .open_built_in_webview_session(&local, owo_mux_core::MuxBuiltInSurface::Kanban)?,
        (kanban_id, false)
    );
    assert_eq!(controller.active_session_id(), Some(kanban_id));
    assert_eq!(controller.sessions().len(), 3);
    Ok(())
}

#[test]
fn external_app_window_key_validation_and_surface_mutual_exclusion() -> Result<(), CoreError> {
    let valid = ExternalAppTarget::new(
        Some("net.runelite.launcher".into()),
        Some("RuneLite".into()),
        Some(4242),
        None,
    )?
    .with_window_key(Some("  consts-models:1  ".into()))?;
    assert_eq!(valid.window_key.as_deref(), Some("consts-models:1"));
    assert_eq!(valid.validated()?.window_key.as_deref(), Some("consts-models:1"));

    for bad in ["", "   ", "-leading", "has space", "bad/slash", "bad;cmd", "ctrl\nchar"] {
        assert!(
            ExternalAppTarget::new(None, None, Some(4242), None)?
                .with_window_key(Some(bad.into()))
                .is_err(),
            "expected window_key `{bad}` to be rejected"
        );
    }

    let surface = ExternalAppTarget::parse_surface("print/jobs")?;
    assert!(
        ExternalAppTarget::from_surface(surface, None)?
            .with_window_key(Some("consts-models:1".into()))
            .is_err(),
        "surface target must reject window_key"
    );
    Ok(())
}

#[test]
fn register_external_app_session_distinguishes_same_pid_windows_by_window_key()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let local = HostId::new("local");

    let main_id = controller.register_external_app_session(
        &local,
        "RuneLite".into(),
        ExternalAppTarget::new(
            Some("net.runelite.launcher".into()),
            Some("RuneLite".into()),
            Some(9900),
            None,
        )?,
        None,
    )?;
    let models_id = controller.register_external_app_session(
        &local,
        "consts-Models".into(),
        ExternalAppTarget::new(
            Some("net.runelite.launcher".into()),
            Some("RuneLite".into()),
            Some(9900),
            None,
        )?
        .with_window_key(Some("consts-models:1".into()))?,
        None,
    )?;
    let window_a = controller.register_external_app_session(
        &local,
        "Window A".into(),
        ExternalAppTarget::new(None, None, Some(9900), None)?
            .with_window_key(Some("a".into()))?,
        None,
    )?;
    let window_b = controller.register_external_app_session(
        &local,
        "Window B".into(),
        ExternalAppTarget::new(None, None, Some(9900), None)?
            .with_window_key(Some("b".into()))?,
        None,
    )?;

    assert_ne!(main_id, models_id);
    assert_ne!(window_a, window_b);
    assert_ne!(models_id, window_a);
    assert_eq!(controller.sessions().len(), 4);

    // Repeating the same window_key upserts in place; window_key: None still upserts main_id only.
    let models_upsert = controller.register_external_app_session(
        &local,
        "consts-Models (Updated)".into(),
        ExternalAppTarget::new(None, None, Some(9900), None)?
            .with_window_key(Some("consts-models:1".into()))?,
        None,
    )?;
    assert_eq!(models_upsert, models_id);
    let main_upsert = controller.register_external_app_session(
        &local,
        "RuneLite Main".into(),
        ExternalAppTarget::new(None, None, Some(9900), None)?,
        None,
    )?;
    assert_eq!(main_upsert, main_id);
    assert_eq!(controller.sessions().len(), 4);

    assert_eq!(
        controller
            .session(main_id)
            .and_then(|s| s.external_app.as_ref())
            .and_then(|ext| ext.window_key.as_deref()),
        None
    );
    assert_eq!(
        controller
            .session(models_id)
            .and_then(|s| s.external_app.as_ref())
            .and_then(|ext| ext.window_key.as_deref()),
        Some("consts-models:1")
    );
    assert_eq!(
        controller.session(models_id).map(|s| s.title.as_str()),
        Some("consts-Models (Updated)")
    );
    Ok(())
}

#[test]
fn helper_liveness_ignores_stopped_status_and_tracks_pty_exit() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(local_host());
    let helper = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper, true)?;

    // Idle at prompt (`SessionStatus::Stopped`) keeps the Helper live and docked.
    controller.set_session_status(helper, SessionStatus::Stopped)?;
    assert_eq!(controller.session(helper).map(|s| s.pty_exited), Some(false));
    assert_eq!(controller.helper_session_id(), Some(helper));
    assert!(controller.helper_session_ids().contains(&helper));

    // Only a real PTY exit marks the Helper dead.
    assert!(controller.mark_session_pty_exited(helper)?);
    assert!(!controller.mark_session_pty_exited(helper)?);
    assert_eq!(controller.session(helper).map(|s| s.pty_exited), Some(true));
    assert_eq!(controller.helper_session_id(), None);
    assert!(controller.helper_session_ids().is_empty());
    Ok(())
}

#[test]
fn close_session_skips_helper_sessions_when_picking_active_fallback() -> Result<(), CoreError> {
    // [s1, s2, helper]: closing s2 must fall back to s1, never helper.
    let mut controller = CockpitController::new(local_host());
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let helper = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper, true)?;
    controller.focus_session(s2)?;

    controller.close_session(s2)?;
    assert_eq!(controller.active_session_id(), Some(s1));

    // Closing the last non-helper session leaves active_session_id as None, never helper.
    controller.close_session(s1)?;
    assert_eq!(controller.active_session_id(), None);

    // [s1, helper, s2]: closing s1 must skip helper and focus s2.
    let mut controller = CockpitController::new(local_host());
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let helper = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper, true)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    controller.focus_session(s1)?;

    controller.close_session(s1)?;
    assert_eq!(controller.active_session_id(), Some(s2));

    controller.clear_active_session();
    assert_eq!(controller.active_session_id(), None);
    Ok(())
}
