use code_buddy_core::{
    ALARMED_FRAME_DURATION_MS, BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyError,
    BuddyPose, BuddySpecies, BuddyStateController, CockpitController, Host, HostId,
    MAX_CUSTOM_NOTE_CHARS, MAX_CUSTOM_SPRITE_DIM, MAX_PILL_LABEL_CHARS, SNOOZING_FRAME_DURATION_MS,
    SessionStatus, TYPING_FRAME_DURATION_MS, TicketId, WAVING_FRAME_DURATION_MS,
    compact_pill_label, frame_index_at, parse_species_name, pose_for_status,
};

fn build_controller_with_local_and_remote_hosts() -> CockpitController {
    let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
    let register_result =
        controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini"));
    assert_eq!(register_result, Ok(()));
    controller
}

#[test]
fn maps_every_session_status_to_its_expected_buddy_pose() {
    assert_eq!(pose_for_status(SessionStatus::Running), BuddyPose::Typing);
    assert_eq!(
        pose_for_status(SessionStatus::NeedsAttention),
        BuddyPose::Waving
    );
    assert_eq!(pose_for_status(SessionStatus::Stopped), BuddyPose::Snoozing);
    assert_eq!(pose_for_status(SessionStatus::Error), BuddyPose::Alarmed);
}

#[test]
fn animation_frame_boundaries_advance_deterministically_and_wrap() {
    let cases = [
        (BuddyPose::Typing, TYPING_FRAME_DURATION_MS),
        (BuddyPose::Waving, WAVING_FRAME_DURATION_MS),
        (BuddyPose::Snoozing, SNOOZING_FRAME_DURATION_MS),
        (BuddyPose::Alarmed, ALARMED_FRAME_DURATION_MS),
    ];

    for (pose, duration_ms) in cases {
        assert_eq!(frame_index_at(pose, 0), 0);
        assert_eq!(frame_index_at(pose, duration_ms - 1), 0);
        assert_eq!(frame_index_at(pose, duration_ms), 1);
        assert_eq!(frame_index_at(pose, duration_ms * 2 - 1), 1);
        assert_eq!(frame_index_at(pose, duration_ms * 2), 2);
        assert_eq!(frame_index_at(pose, duration_ms * 3), 3);
        assert_eq!(
            frame_index_at(pose, duration_ms * BUDDY_ANIMATION_FRAME_COUNT as u64),
            0
        );
        assert!(frame_index_at(pose, u64::MAX) < BUDDY_ANIMATION_FRAME_COUNT);
    }
}

#[test]
fn compact_pill_label_prefers_linked_ticket_then_project_folder_then_session_title() {
    let mut controller = build_controller_with_local_and_remote_hosts();
    let local_id = HostId::new("mbp");

    let session_a = controller
        .create_session(
            &local_id,
            "zsh #1".into(),
            Some("/Volumes/Tabletop/Office/code-buddy".into()),
        )
        .ok();
    assert!(session_a.is_some());
    let Some(session_a) = session_a else {
        return;
    };

    // Working directory basename beats raw shell title when no Ticket is linked.
    let Some(session_ref) = controller.session(session_a) else {
        return;
    };
    assert_eq!(compact_pill_label(session_ref), "code-buddy");

    // Linked Ticket beats working directory basename.
    let mut ticket_session = session_ref.clone();
    ticket_session.linked_ticket_id = Some(TicketId::new("constdecimalserrno/code-buddy#13"));
    assert_eq!(compact_pill_label(&ticket_session), "#13");

    // Non-GitHub Ticket IDs without `#` still render cleanly.
    ticket_session.linked_ticket_id = Some(TicketId::new("WAY-42"));
    assert_eq!(compact_pill_label(&ticket_session), "WAY-42");

    // Trailing slashes on working directory are stripped cleanly.
    let mut slash_session = session_ref.clone();
    slash_session.working_directory = Some("/Users/dev/system-tui///".into());
    assert_eq!(compact_pill_label(&slash_session), "system-tui");

    // Root directory falls back to Session title.
    let mut root_session = session_ref.clone();
    root_session.working_directory = Some("/".into());
    assert_eq!(compact_pill_label(&root_session), "zsh #1");

    // Overlong labels truncate cleanly to MAX_PILL_LABEL_CHARS with ellipsis (UTF-8 safe).
    let mut long_session = session_ref.clone();
    long_session.working_directory = Some("/tmp/super-extra-long-project-name-αβγδε".into());
    let truncated = compact_pill_label(&long_session);
    assert_eq!(truncated.chars().count(), MAX_PILL_LABEL_CHARS);
    assert!(truncated.ends_with('\u{2026}'));
}

#[test]
fn species_parser_handles_canonical_aliases_and_rejects_unknown_names() {
    assert_eq!(parse_species_name("red-panda"), Ok(BuddySpecies::RedPanda));
    assert_eq!(parse_species_name("Red_Panda"), Ok(BuddySpecies::RedPanda));
    assert_eq!(parse_species_name("redpanda"), Ok(BuddySpecies::RedPanda));
    assert_eq!(parse_species_name("CAT"), Ok(BuddySpecies::Cat));
    assert_eq!(parse_species_name("frog"), Ok(BuddySpecies::Frog));
    assert_eq!(parse_species_name("fox"), Ok(BuddySpecies::Fox));
    assert_eq!(parse_species_name("capybara"), Ok(BuddySpecies::Capybara));
    assert_eq!(parse_species_name("owl"), Ok(BuddySpecies::Owl));
    assert_eq!(
        parse_species_name("dragon"),
        Err(BuddyError::UnknownSpeciesName("dragon".into()))
    );
}

#[test]
fn projects_live_status_transitions_active_focus_and_remote_lid_safe_badges() {
    let mut controller = build_controller_with_local_and_remote_hosts();
    let local_id = HostId::new("mbp");
    let remote_id = HostId::new("mini");

    let local_session = controller
        .create_session(&local_id, "local".into(), Some("/work/code-buddy".into()))
        .ok();
    let remote_session = controller
        .create_session(&remote_id, "remote".into(), Some("/work/system-tui".into()))
        .ok();
    assert!(local_session.is_some());
    assert!(remote_session.is_some());
    let (Some(local_session), Some(remote_session)) = (local_session, remote_session) else {
        return;
    };

    // remote_session is currently active; put local_session into NeedsAttention.
    assert_eq!(
        controller.set_session_status(local_session, SessionStatus::NeedsAttention),
        Ok(())
    );
    assert_eq!(
        controller.set_session_status(remote_session, SessionStatus::Error),
        Ok(())
    );

    let buddy_controller = BuddyStateController::new();
    let views = buddy_controller.project_buddies(&controller, 1_000);
    assert_eq!(views.len(), 2);

    assert_eq!(views[0].session_id, local_session);
    assert_eq!(views[0].species, BuddySpecies::RedPanda);
    assert_eq!(views[0].pose, BuddyPose::Waving);
    assert!(!views[0].is_active);
    assert!(views[0].unread_attention);
    assert_eq!(views[0].pill_label, "code-buddy");
    assert_eq!(views[0].lid_safe_badge, None);

    assert_eq!(views[1].session_id, remote_session);
    assert_eq!(views[1].species, BuddySpecies::Cat);
    assert_eq!(views[1].pose, BuddyPose::Alarmed);
    assert!(views[1].is_active);
    assert!(!views[1].unread_attention);
    assert_eq!(views[1].pill_label, "system-tui");
    assert_eq!(views[1].lid_safe_badge.as_deref(), Some("Lid-safe (mini)"));

    // Focusing local_session shifts active highlight and clears unread attention.
    assert_eq!(controller.focus_session(local_session), Ok(()));
    assert_eq!(
        controller.set_session_status(remote_session, SessionStatus::Stopped),
        Ok(())
    );
    let updated = buddy_controller.project_buddies(&controller, 2_000);
    assert!(updated[0].is_active);
    assert!(!updated[0].unread_attention);
    assert!(!updated[1].is_active);
    assert_eq!(updated[1].pose, BuddyPose::Snoozing);
}

#[test]
fn buddy_overrides_validate_inputs_preserve_state_on_error_and_prune_closed_sessions() {
    let mut controller = build_controller_with_local_and_remote_hosts();
    let local_id = HostId::new("mbp");
    let session_a = controller
        .create_session(&local_id, "agent-a".into(), None)
        .ok();
    let session_b = controller
        .create_session(&local_id, "agent-b".into(), None)
        .ok();
    let (Some(session_a), Some(session_b)) = (session_a, session_b) else {
        return;
    };

    let mut buddy_controller = BuddyStateController::new();

    // Valid species override and note override.
    buddy_controller.set_species_override(session_a, BuddySpecies::Owl);
    assert_eq!(
        buddy_controller.set_note(session_a, Some("  reviewing PR  ".into())),
        Ok(())
    );

    let views = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(views[0].species, BuddySpecies::Owl);
    assert_eq!(views[0].note.as_deref(), Some("reviewing PR"));

    // Invalid note errors must leave existing note untouched (PROG-019).
    assert_eq!(
        buddy_controller.set_note(session_a, Some("   ".into())),
        Err(BuddyError::EmptyNote)
    );
    let too_long = "x".repeat(MAX_CUSTOM_NOTE_CHARS + 1);
    assert_eq!(
        buddy_controller.set_note(session_a, Some(too_long)),
        Err(BuddyError::NoteTooLong {
            max: MAX_CUSTOM_NOTE_CHARS,
            actual: MAX_CUSTOM_NOTE_CHARS + 1,
        })
    );
    let after_failed_note = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(after_failed_note[0].note.as_deref(), Some("reviewing PR"));

    // Boundary: note of exact MAX_CUSTOM_NOTE_CHARS succeeds.
    let exact_note = "a".repeat(MAX_CUSTOM_NOTE_CHARS);
    assert_eq!(
        buddy_controller.set_note(session_a, Some(exact_note.clone())),
        Ok(())
    );
    assert_eq!(
        buddy_controller.project_buddies(&controller, 0)[0]
            .note
            .as_deref(),
        Some(exact_note.as_str())
    );

    // Custom RGBA sprite validation: zero dim, oversized dim, and wrong buffer length fail cleanly.
    assert_eq!(
        buddy_controller.set_custom_sprite(session_a, 0, 16, Vec::new()),
        Err(BuddyError::InvalidSpriteDimensions {
            width: 0,
            height: 16,
        })
    );
    assert_eq!(
        buddy_controller.set_custom_sprite(
            session_a,
            MAX_CUSTOM_SPRITE_DIM + 1,
            16,
            vec![0; (MAX_CUSTOM_SPRITE_DIM as usize + 1) * 16 * 4]
        ),
        Err(BuddyError::InvalidSpriteDimensions {
            width: MAX_CUSTOM_SPRITE_DIM + 1,
            height: 16,
        })
    );
    assert_eq!(
        buddy_controller.set_custom_sprite(session_a, 16, 16, vec![255; 10]),
        Err(BuddyError::SpriteBufferLengthMismatch {
            expected: 16 * 16 * 4,
            actual: 10,
        })
    );
    // Species override stays intact after failed custom sprite calls.
    assert!(
        buddy_controller.project_buddies(&controller, 0)[0]
            .custom_sprite
            .is_none()
    );
    assert_eq!(
        buddy_controller.project_buddies(&controller, 0)[0].species,
        BuddySpecies::Owl
    );

    // Valid custom RGBA grid attaches cleanly.
    let grid_dim = BUDDY_SPRITE_GRID_SIZE as u32;
    let valid_rgba = vec![255u8; BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * 4];
    assert_eq!(
        buddy_controller.set_custom_sprite(session_a, grid_dim, grid_dim, valid_rgba.clone()),
        Ok(())
    );
    let with_custom = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(
        with_custom[0].custom_sprite.as_ref().map(|grid| (
            grid.width,
            grid.height,
            grid.rgba.len()
        )),
        Some((grid_dim, grid_dim, valid_rgba.len()))
    );

    // Clearing sprite override restores default assigned species (`RedPanda`) and drops custom grid.
    buddy_controller.clear_sprite_override(session_a);
    let cleared = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(cleared[0].species, BuddySpecies::RedPanda);
    assert!(cleared[0].custom_sprite.is_none());

    // Closing session_a and pruning removes its stored customization while keeping session_b.
    buddy_controller.set_species_override(session_a, BuddySpecies::Frog);
    buddy_controller.set_species_override(session_b, BuddySpecies::Fox);
    assert_eq!(controller.close_session(session_a), Ok(()));
    buddy_controller.prune_closed_sessions(controller.sessions());
    assert!(!buddy_controller.has_customization(session_a));
    assert!(buddy_controller.has_customization(session_b));
}

#[test]
fn frame_signature_changes_only_when_visible_buddy_frame_changes() {
    let mut controller = build_controller_with_local_and_remote_hosts();
    let local_id = HostId::new("mbp");
    let session = controller
        .create_session(&local_id, "agent".into(), None)
        .ok();
    assert!(session.is_some());

    let buddy_controller = BuddyStateController::new();
    let sig_t0 = buddy_controller.frame_signature(&controller, 0);
    let sig_same_frame =
        buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS - 1);
    let sig_next_frame = buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS);

    assert_eq!(sig_t0, sig_same_frame);
    assert_ne!(sig_t0, sig_next_frame);
}
