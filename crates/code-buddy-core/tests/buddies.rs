use code_buddy_core::{
    ALARMED_FRAME_DURATION_MS, BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyError,
    BuddyPose, BuddySpecies, BuddyStateController, CockpitController, Host, HostId,
    MAX_BUDDY_NOTE_DISPLAY_CHARS, MAX_CUSTOM_NOTE_CHARS, MAX_CUSTOM_SPRITE_DIM,
    MAX_PILL_LABEL_CHARS, SNOOZING_FRAME_DURATION_MS, SessionId, SessionStatus,
    TYPING_FRAME_DURATION_MS, Ticket, TicketId, TicketState, WAVING_FRAME_DURATION_MS,
    compact_pill_label, frame_index_at, frame_index_for_session, parse_species_name,
    pose_for_status, species_index,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn build_controller_with_local_and_remote_hosts()
-> Result<CockpitController, Box<dyn std::error::Error>> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    Ok(controller)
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
fn animation_frame_boundaries_advance_deterministically_for_eight_and_seven_frame_sheets() {
    assert_eq!(BUDDY_ANIMATION_FRAME_COUNT, 8);
    assert_eq!(BUDDY_SPRITE_GRID_SIZE, 32);
    assert_eq!(TYPING_FRAME_DURATION_MS, 125);
    assert_eq!(WAVING_FRAME_DURATION_MS, 125);
    assert_eq!(SNOOZING_FRAME_DURATION_MS, 500);
    assert_eq!(ALARMED_FRAME_DURATION_MS, 110);

    let cases = [
        (BuddyPose::Typing, TYPING_FRAME_DURATION_MS),
        (BuddyPose::Waving, WAVING_FRAME_DURATION_MS),
        (BuddyPose::Snoozing, SNOOZING_FRAME_DURATION_MS),
        (BuddyPose::Alarmed, ALARMED_FRAME_DURATION_MS),
    ];

    for (pose, duration_ms) in cases {
        assert_eq!(BuddySpecies::Mumbo.frame_count(), 8);
        assert_eq!(frame_index_at(BuddySpecies::Mumbo, pose, 0), 0);
        assert_eq!(
            frame_index_at(BuddySpecies::Mumbo, pose, duration_ms - 1),
            0
        );
        assert_eq!(frame_index_at(BuddySpecies::Mumbo, pose, duration_ms), 1);
        assert_eq!(
            frame_index_at(BuddySpecies::Mumbo, pose, duration_ms * 8 - 1),
            7
        );
        assert_eq!(
            frame_index_at(
                BuddySpecies::Mumbo,
                pose,
                duration_ms * BUDDY_ANIMATION_FRAME_COUNT as u64
            ),
            0
        );
        assert!(frame_index_at(BuddySpecies::Mumbo, pose, u64::MAX) < BUDDY_ANIMATION_FRAME_COUNT);

        assert_eq!(BuddySpecies::LilCoach.frame_count(), 7);
        assert_eq!(
            frame_index_at(BuddySpecies::LilCoach, pose, duration_ms * 7 - 1),
            6
        );
        assert_eq!(
            frame_index_at(BuddySpecies::LilCoach, pose, duration_ms * 7),
            0
        );
        assert!(frame_index_at(BuddySpecies::LilCoach, pose, u64::MAX) < 7);
    }
}

#[test]
fn session_frame_stagger_uses_whole_frames_without_mid_frame_repaint_churn() {
    let session_1 = SessionId::new(1);
    let session_2 = SessionId::new(2);
    let session_3 = SessionId::new(3);
    let session_8 = SessionId::new(8);

    assert_eq!(
        frame_index_for_session(BuddySpecies::Mumbo, session_1, BuddyPose::Typing, 0),
        0
    );
    assert_eq!(
        frame_index_for_session(BuddySpecies::Mumbo, session_2, BuddyPose::Typing, 0),
        1
    );
    assert_eq!(
        frame_index_for_session(BuddySpecies::Mumbo, session_3, BuddyPose::Typing, 0),
        2
    );
    assert_eq!(
        frame_index_for_session(
            BuddySpecies::Mumbo,
            session_2,
            BuddyPose::Typing,
            TYPING_FRAME_DURATION_MS - 1
        ),
        1
    );
    assert_eq!(
        frame_index_for_session(
            BuddySpecies::Mumbo,
            session_2,
            BuddyPose::Typing,
            TYPING_FRAME_DURATION_MS
        ),
        2
    );

    assert_eq!(
        frame_index_for_session(BuddySpecies::LilCoach, session_8, BuddyPose::Typing, 0),
        0
    );
    assert_eq!(
        frame_index_for_session(BuddySpecies::Mumbo, session_8, BuddyPose::Typing, 0),
        7
    );
    assert!(
        frame_index_for_session(
            BuddySpecies::LilCoach,
            SessionId::new(0),
            BuddyPose::Alarmed,
            u64::MAX
        ) < BuddySpecies::LilCoach.frame_count()
    );
}

#[test]
fn compact_pill_label_prefers_linked_ticket_then_project_folder_then_session_title() -> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");

    let session_a = controller.create_session(
        &local_id,
        "zsh #1".into(),
        Some("/workspace/code-buddy".into()),
    )?;

    let session_ref = controller
        .session(session_a)
        .ok_or("expected newly created session to exist")?;
    assert_eq!(compact_pill_label(session_ref), "code-buddy");

    let mut ticket_session = session_ref.clone();
    ticket_session.linked_ticket_id = Some(TicketId::new("constdecimalserrno/code-buddy#13"));
    assert_eq!(compact_pill_label(&ticket_session), "#13");

    ticket_session.linked_ticket_id = Some(TicketId::new("WAY-42"));
    assert_eq!(compact_pill_label(&ticket_session), "WAY-42");

    let mut slash_session = session_ref.clone();
    slash_session.working_directory = Some("/home/user/system-tui///".into());
    assert_eq!(compact_pill_label(&slash_session), "system-tui");

    let mut root_session = session_ref.clone();
    root_session.working_directory = Some("/".into());
    assert_eq!(compact_pill_label(&root_session), "zsh #1");

    let mut long_session = session_ref.clone();
    long_session.working_directory = Some("/tmp/super-extra-long-project-name-αβγδε".into());
    let truncated = compact_pill_label(&long_session);
    assert_eq!(truncated.chars().count(), MAX_PILL_LABEL_CHARS);
    assert!(truncated.ends_with('\u{2026}'));
    Ok(())
}

#[test]
fn species_parser_handles_fitness_frenzy_names_aliases_legacy_names_and_rejects_unknown() {
    for (idx, species) in BuddySpecies::ALL.iter().enumerate() {
        assert_eq!(species_index(*species), idx);
        assert_eq!(parse_species_name(species.slug()), Ok(*species));
        assert_eq!(parse_species_name(species.label()), Ok(*species));
    }

    assert_eq!(
        BuddySpecies::DEFAULT_ROTATION,
        [
            BuddySpecies::Mumbo,
            BuddySpecies::Crypto,
            BuddySpecies::Jumper,
            BuddySpecies::Shiney,
            BuddySpecies::MrMelts,
            BuddySpecies::Cake,
            BuddySpecies::Caky3,
            BuddySpecies::MiniCoach,
        ]
    );
    assert_eq!(BuddySpecies::ALL.len(), 13);
    assert_eq!(BuddySpecies::from_sequence(0), BuddySpecies::Mumbo);
    assert_eq!(BuddySpecies::from_sequence(1), BuddySpecies::Crypto);
    assert_eq!(BuddySpecies::from_sequence(2), BuddySpecies::Jumper);
    assert_eq!(BuddySpecies::from_sequence(7), BuddySpecies::MiniCoach);
    assert_eq!(BuddySpecies::from_sequence(8), BuddySpecies::Mumbo);

    assert_eq!(parse_species_name("penguin"), Ok(BuddySpecies::Mumbo));
    assert_eq!(parse_species_name("alien"), Ok(BuddySpecies::Crypto));
    assert_eq!(parse_species_name("robot"), Ok(BuddySpecies::LilCoach));
    assert_eq!(parse_species_name("lil-coach"), Ok(BuddySpecies::LilCoach));
    assert_eq!(parse_species_name("game"), Ok(BuddySpecies::Jumper));
    assert_eq!(parse_species_name("coin"), Ok(BuddySpecies::Shiney));
    assert_eq!(parse_species_name("Mr. Melts"), Ok(BuddySpecies::MrMelts));
    assert_eq!(parse_species_name("cone"), Ok(BuddySpecies::MrMelts));
    assert_eq!(parse_species_name("hbd"), Ok(BuddySpecies::Cake));
    assert_eq!(parse_species_name("rs"), Ok(BuddySpecies::Caky3));
    assert_eq!(
        parse_species_name("mini-coach"),
        Ok(BuddySpecies::MiniCoach)
    );
    assert_eq!(parse_species_name("bronze"), Ok(BuddySpecies::Bronze));
    assert_eq!(parse_species_name("silver"), Ok(BuddySpecies::Silver));
    assert_eq!(parse_species_name("gold"), Ok(BuddySpecies::Gold));
    assert_eq!(parse_species_name("diamond"), Ok(BuddySpecies::Diamond));

    assert_eq!(parse_species_name("red_panda"), Ok(BuddySpecies::Mumbo));
    assert_eq!(parse_species_name("red-panda"), Ok(BuddySpecies::Mumbo));
    assert_eq!(parse_species_name("cat"), Ok(BuddySpecies::Crypto));
    assert_eq!(parse_species_name("frog"), Ok(BuddySpecies::LilCoach));
    assert_eq!(parse_species_name("fox"), Ok(BuddySpecies::Jumper));
    assert_eq!(parse_species_name("capybara"), Ok(BuddySpecies::Shiney));
    assert_eq!(parse_species_name("owl"), Ok(BuddySpecies::MrMelts));

    assert_eq!(
        parse_species_name("dragon"),
        Err(BuddyError::UnknownSpeciesName("dragon".into()))
    );
}

#[test]
fn projects_live_status_transitions_active_focus_and_remote_lid_safe_badges() -> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let remote_id = HostId::new("devbox");

    let local_session =
        controller.create_session(&local_id, "local".into(), Some("/work/code-buddy".into()))?;
    let remote_session =
        controller.create_session(&remote_id, "remote".into(), Some("/work/system-tui".into()))?;

    controller.set_session_status(local_session, SessionStatus::NeedsAttention)?;
    controller.set_session_status(remote_session, SessionStatus::Error)?;

    let buddy_controller = BuddyStateController::new();
    let views = buddy_controller.project_buddies(&controller, 1_000);
    assert_eq!(views.len(), 2);

    assert_eq!(views[0].session_id, local_session);
    assert_eq!(views[0].species, BuddySpecies::Mumbo);
    assert_eq!(views[0].pose, BuddyPose::Waving);
    assert!(!views[0].is_active);
    assert!(views[0].unread_attention);
    assert_eq!(views[0].pill_label, "code-buddy");
    assert_eq!(views[0].lid_safe_badge, None);

    assert_eq!(views[1].session_id, remote_session);
    assert_eq!(views[1].species, BuddySpecies::Crypto);
    assert_eq!(views[1].pose, BuddyPose::Alarmed);
    assert!(views[1].is_active);
    assert!(!views[1].unread_attention);
    assert_eq!(views[1].pill_label, "system-tui");
    assert_eq!(
        views[1].lid_safe_badge.as_deref(),
        Some("Lid-safe (devbox)")
    );

    controller.focus_session(local_session)?;
    controller.set_session_status(remote_session, SessionStatus::Stopped)?;
    let updated = buddy_controller.project_buddies(&controller, 2_000);
    assert!(updated[0].is_active);
    assert!(!updated[0].unread_attention);
    assert!(!updated[1].is_active);
    assert_eq!(updated[1].pose, BuddyPose::Snoozing);
    Ok(())
}

#[test]
fn dispatched_ticket_buddy_note_strips_redundant_ticket_number_and_truncates() -> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let ticket_id = TicketId::new("constdecimalserrno/code-buddy#27");
    controller.sync_tickets(vec![Ticket {
        id: ticket_id.clone(),
        number: 27,
        repository: "constdecimalserrno/code-buddy".into(),
        title: "Build: Use actual Fitness Frenzy sprite pets & animations".into(),
        state: TicketState::Active,
        linked_session_id: None,
    }]);

    let session_id = controller.create_session(&local_id, "code-buddy".into(), None)?;
    controller.link_session_to_ticket(
        session_id,
        ticket_id,
        Some("#27 Build: Use actual Fitness Frenzy sprite pets & animations".into()),
    )?;

    let buddy_controller = BuddyStateController::new();
    let views = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(views[0].pill_label, "#27");
    let note = views[0]
        .note
        .as_deref()
        .ok_or("expected truncated note for dispatched ticket")?;
    assert!(!note.starts_with("#27"));
    assert_eq!(note.chars().count(), MAX_BUDDY_NOTE_DISPLAY_CHARS);
    assert!(note.ends_with('\u{2026}'));
    Ok(())
}

#[test]
fn buddy_overrides_validate_inputs_preserve_state_on_error_and_prune_closed_sessions() -> TestResult
{
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let session_a = controller.create_session(&local_id, "agent-a".into(), None)?;
    let session_b = controller.create_session(&local_id, "agent-b".into(), None)?;

    let mut buddy_controller = BuddyStateController::new();

    buddy_controller.set_species_override(session_a, BuddySpecies::Diamond);
    buddy_controller.set_note(session_a, Some("  reviewing PR  ".into()))?;

    let views = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(views[0].species, BuddySpecies::Diamond);
    assert_eq!(views[0].note.as_deref(), Some("reviewing PR"));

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

    let exact_note = "a".repeat(MAX_CUSTOM_NOTE_CHARS);
    buddy_controller.set_note(session_a, Some(exact_note))?;
    let displayed_note = buddy_controller.project_buddies(&controller, 0)[0]
        .note
        .clone()
        .ok_or("expected displayed note")?;
    assert_eq!(displayed_note.chars().count(), MAX_BUDDY_NOTE_DISPLAY_CHARS);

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
    assert!(
        buddy_controller.project_buddies(&controller, 0)[0]
            .custom_sprite
            .is_none()
    );
    assert_eq!(
        buddy_controller.project_buddies(&controller, 0)[0].species,
        BuddySpecies::Diamond
    );

    buddy_controller.set_custom_sprite(
        session_a,
        MAX_CUSTOM_SPRITE_DIM,
        1,
        vec![128u8; MAX_CUSTOM_SPRITE_DIM as usize * 4],
    )?;

    let grid_dim = BUDDY_SPRITE_GRID_SIZE as u32;
    let valid_rgba = vec![255u8; BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * 4];
    buddy_controller.set_custom_sprite(session_a, grid_dim, grid_dim, valid_rgba.clone())?;
    let with_custom = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(
        with_custom[0].custom_sprite.as_ref().map(|grid| (
            grid.width(),
            grid.height(),
            grid.rgba().len()
        )),
        Some((grid_dim, grid_dim, valid_rgba.len()))
    );

    buddy_controller.clear_sprite_override(session_a);
    let cleared = buddy_controller.project_buddies(&controller, 0);
    assert_eq!(cleared[0].species, BuddySpecies::Mumbo);
    assert!(cleared[0].custom_sprite.is_none());

    buddy_controller.set_species_override(session_a, BuddySpecies::LilCoach);
    buddy_controller.set_species_override(session_b, BuddySpecies::Jumper);
    controller.close_session(session_a)?;
    buddy_controller.prune_closed_sessions(controller.sessions());
    assert!(!buddy_controller.has_customization(session_a));
    assert!(buddy_controller.has_customization(session_b));
    Ok(())
}

#[test]
fn frame_signature_tracks_animation_and_rendered_attributes_and_stays_quiet_for_static_custom_sprites()
-> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let session = controller.create_session(&local_id, "agent".into(), None)?;

    let mut buddy_controller = BuddyStateController::new();
    let sig_t0 = buddy_controller.frame_signature(&controller, 0);
    let sig_same_frame =
        buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS - 1);
    let sig_next_frame = buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS);

    assert_eq!(sig_t0, sig_same_frame);
    assert_ne!(sig_t0, sig_next_frame);

    buddy_controller.set_note(session, Some("testing".into()))?;
    let sig_with_note = buddy_controller.frame_signature(&controller, 0);
    assert_ne!(sig_t0, sig_with_note);

    controller.set_session_working_directory(session, "/work/new-project".into())?;
    let sig_with_cwd = buddy_controller.frame_signature(&controller, 0);
    assert_ne!(sig_with_note, sig_with_cwd);

    buddy_controller.set_custom_sprite(session, 4, 4, vec![200u8; 4 * 4 * 4])?;
    let sig_custom_t0 = buddy_controller.frame_signature(&controller, 0);
    let sig_custom_t1 = buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS);
    let sig_custom_t2 = buddy_controller.frame_signature(&controller, TYPING_FRAME_DURATION_MS * 2);
    assert_eq!(sig_custom_t0, sig_custom_t1);
    assert_eq!(sig_custom_t0, sig_custom_t2);
    Ok(())
}

#[test]
fn frame_signature_matches_full_projection_for_custom_sprites_tickets_truncation_and_remote_badges()
-> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let remote_id = HostId::new("devbox");

    let s_ticket = controller.create_session(&local_id, "ticket-work".into(), None)?;
    let ticket_id = TicketId::new("constdecimalserrno/code-buddy#27");
    controller.sync_tickets(vec![Ticket {
        id: ticket_id.clone(),
        number: 27,
        repository: "constdecimalserrno/code-buddy".into(),
        title: "Long multi-byte ticket title — café 🚀".into(),
        state: TicketState::Active,
        linked_session_id: None,
    }]);
    controller.link_session_to_ticket(
        s_ticket,
        ticket_id,
        Some("#27 — Long multi-byte ticket title — café 🚀".into()),
    )?;

    let s_remote_custom = controller.create_session(
        &remote_id,
        "remote-custom".into(),
        Some("/workspace/very-long-project-name-exceeding-pill".into()),
    )?;
    controller.set_session_status(s_remote_custom, SessionStatus::NeedsAttention)?;

    let mut buddy_controller = BuddyStateController::new();
    buddy_controller.set_custom_sprite(
        s_remote_custom,
        MAX_CUSTOM_SPRITE_DIM,
        MAX_CUSTOM_SPRITE_DIM,
        vec![0x5Au8; (MAX_CUSTOM_SPRITE_DIM * MAX_CUSTOM_SPRITE_DIM * 4) as usize],
    )?;
    buddy_controller.set_note(
        s_remote_custom,
        Some("Custom override note with café 🚀".into()),
    )?;

    let reference_signature = |now_ms: u64| -> u64 {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0100_0000_01b3;
        let fold_bytes = |mut h: u64, bytes: &[u8]| -> u64 {
            for &b in bytes {
                h ^= u64::from(b);
                h = h.wrapping_mul(PRIME);
            }
            h
        };
        let fold_u64 = |h: u64, v: u64| fold_bytes(h, &v.to_le_bytes());
        let fold_str = |h: u64, s: &str| fold_bytes(fold_u64(h, s.len() as u64), s.as_bytes());
        let fold_opt = |h: u64, opt: Option<&str>| match opt {
            None => fold_bytes(h, &[0]),
            Some(s) => fold_str(fold_bytes(h, &[1]), s),
        };

        let views = buddy_controller.project_buddies(&controller, now_ms);
        let mut h = fold_u64(OFFSET, views.len() as u64);
        for view in &views {
            h = fold_u64(h, view.session_id.raw());
            h = fold_u64(h, view.pose.index() as u64);
            let frame = if view.custom_sprite.is_some() {
                0
            } else {
                view.frame_index as u64
            };
            h = fold_u64(h, frame);
            h = fold_u64(h, view.icon.dense_index() as u64);
            match view.custom_sprite.as_ref() {
                None => h = fold_bytes(h, &[0]),
                Some(grid) => h = fold_u64(fold_bytes(h, &[1]), grid.content_hash()),
            }
            h = fold_u64(h, u64::from(view.is_active));
            h = fold_u64(h, u64::from(view.unread_attention));
            h = fold_str(h, &view.pill_label);
            h = fold_opt(h, view.note.as_deref());
            h = fold_opt(h, view.lid_safe_badge.as_deref());
        }
        h
    };

    for now_ms in [0, 125, 250, 500, 1_000] {
        assert_eq!(
            buddy_controller.frame_signature(&controller, now_ms),
            reference_signature(now_ms),
            "zero-alloc frame_signature diverged from full projection at {now_ms}ms"
        );
    }
    Ok(())
}

#[test]
fn next_frame_deadline_ms_returns_exact_pose_boundaries_and_none_for_empty_or_custom_only()
-> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let mut buddy_controller = BuddyStateController::new();

    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 0),
        None
    );

    let s1 = controller.create_session(&local_id, "idle".into(), None)?;
    controller.set_session_status(s1, SessionStatus::Stopped)?;
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 0),
        Some(SNOOZING_FRAME_DURATION_MS)
    );
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 499),
        Some(SNOOZING_FRAME_DURATION_MS)
    );
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 500),
        Some(SNOOZING_FRAME_DURATION_MS * 2)
    );

    let s2 = controller.create_session(&local_id, "running".into(), None)?;
    controller.set_session_status(s2, SessionStatus::Running)?;
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 100),
        Some(TYPING_FRAME_DURATION_MS)
    );

    let s3 = controller.create_session(&local_id, "err".into(), None)?;
    controller.set_session_status(s3, SessionStatus::Error)?;
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 100),
        Some(ALARMED_FRAME_DURATION_MS)
    );

    let custom_rgba = vec![255u8; 4 * 4 * 4];
    buddy_controller.set_custom_sprite(s1, 4, 4, custom_rgba.clone())?;
    buddy_controller.set_custom_sprite(s2, 4, 4, custom_rgba.clone())?;
    buddy_controller.set_custom_sprite(s3, 4, 4, custom_rgba)?;
    assert_eq!(
        buddy_controller.next_frame_deadline_ms(&controller, 100),
        None
    );
    Ok(())
}

#[test]
fn has_any_sprite_overrides_tracks_icon_and_custom_overrides_only() -> TestResult {
    let mut controller = build_controller_with_local_and_remote_hosts()?;
    let local_id = HostId::new("local");
    let s1 = controller.create_session(&local_id, "one".into(), None)?;
    let s2 = controller.create_session(&local_id, "two".into(), None)?;

    let mut buddy_controller = BuddyStateController::new();
    assert!(!buddy_controller.has_any_sprite_overrides());

    buddy_controller.set_note(s1, Some("just a note".into()))?;
    assert!(!buddy_controller.has_any_sprite_overrides());

    buddy_controller.set_species_override(s1, BuddySpecies::Cake);
    assert!(buddy_controller.has_any_sprite_overrides());

    buddy_controller.set_custom_sprite(s2, 4, 4, vec![255u8; 4 * 4 * 4])?;
    assert!(buddy_controller.has_any_sprite_overrides());

    buddy_controller.clear_sprite_override(s1);
    assert!(buddy_controller.has_any_sprite_overrides());

    buddy_controller.clear_all_sprite_overrides();
    assert!(!buddy_controller.has_any_sprite_overrides());
    assert_eq!(buddy_controller.note_override(s1), Some("just a note"));
    Ok(())
}
