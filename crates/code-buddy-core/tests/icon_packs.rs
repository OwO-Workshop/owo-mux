#![cfg(feature = "sim")]

use std::collections::{BTreeMap, HashSet};

use code_buddy_core::{
    BUDDY_ANIMATION_FRAME_COUNT, BuddyError, BuddyIconId, BuddyPose, BuddySpecies,
    BuddySpriteCommand, BuddyStateController, CockpitController, CockpitRuntime, ControlCommand,
    ControlError, CoreError, DetectedAgentKind, Host, HostId, IconPackId, JsonValue, McpPolicy,
    McpServer, PersistedSession, PersistedSessionsState, STANDARD_BUDDY_FRAME_COUNT,
    SessionIconContext, SessionStatus, SimSessionBackend, SimTerminalBackend, StandardBuddy,
    TYPING_FRAME_DURATION_MS, TerminalSize, apply_buddy_sprite_command,
    apply_restored_session_metadata, capture_persisted_sessions, frame_index_for_icon_at,
    frame_index_for_icon_session, parse_sessions_state, serialize_session_payload,
    serialize_sessions_state,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn build_controller_with_hosts() -> Result<CockpitController, CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    Ok(controller)
}

fn build_sim_runtime() -> Result<CockpitRuntime<SimSessionBackend, SimTerminalBackend>, CoreError> {
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        |size| Ok(SimTerminalBackend::new(size)),
    );
    runtime.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    Ok(runtime)
}

#[test]
fn icon_pack_registry_covers_both_packs_unique_dense_indices_and_wire_id_round_trips() -> TestResult
{
    assert_eq!(IconPackId::default(), IconPackId::FitnessFrenzy);
    assert_eq!(
        IconPackId::ALL,
        [
            IconPackId::FitnessFrenzy,
            IconPackId::CodeBuddyStandard,
            IconPackId::Agent,
        ]
    );
    assert_eq!(IconPackId::FitnessFrenzy.slug(), "fitness_frenzy");
    assert_eq!(IconPackId::FitnessFrenzy.label(), "Fitness Frenzy");
    assert_eq!(IconPackId::CodeBuddyStandard.slug(), "code_buddy_standard");
    assert_eq!(IconPackId::CodeBuddyStandard.label(), "Code Buddy");

    assert_eq!(
        IconPackId::parse("fitness_frenzy"),
        Ok(IconPackId::FitnessFrenzy)
    );
    assert_eq!(
        IconPackId::parse("Fitness-Frenzy"),
        Ok(IconPackId::FitnessFrenzy)
    );
    assert_eq!(
        IconPackId::parse("code_buddy_standard"),
        Ok(IconPackId::CodeBuddyStandard)
    );
    assert_eq!(
        IconPackId::parse("code-buddy"),
        Ok(IconPackId::CodeBuddyStandard)
    );
    assert_eq!(
        IconPackId::parse("standard"),
        Ok(IconPackId::CodeBuddyStandard)
    );
    assert_eq!(
        IconPackId::parse("mystery"),
        Err(BuddyError::UnknownIconPack("mystery".into()))
    );

    assert_eq!(STANDARD_BUDDY_FRAME_COUNT, 8);
    assert_eq!(StandardBuddy::ALL.len(), 8);
    let expected_standard = [
        (StandardBuddy::Squircle, "squircle", "Buddy"),
        (StandardBuddy::Pill, "pill", "Pip"),
        (StandardBuddy::Spark, "spark", "Nova"),
        (StandardBuddy::Hex, "hex", "Hex"),
        (StandardBuddy::Cloud, "cloud", "Puff"),
        (StandardBuddy::Cube, "cube", "Bit"),
        (StandardBuddy::Orbit, "orbit", "Orb"),
        (StandardBuddy::Ghost, "ghost", "Wisp"),
    ];
    for (idx, (buddy, slug, label)) in expected_standard.iter().enumerate() {
        assert_eq!(StandardBuddy::ALL[idx], *buddy);
        assert_eq!(buddy.index(), idx);
        assert_eq!(StandardBuddy::from_sequence(idx), *buddy);
        assert_eq!(StandardBuddy::from_sequence(idx + 8), *buddy);
        assert_eq!(buddy.slug(), *slug);
        assert_eq!(buddy.label(), *label);
        assert_eq!(buddy.frame_count(), STANDARD_BUDDY_FRAME_COUNT);
        assert_eq!(StandardBuddy::parse(slug), Ok(*buddy));
        assert_eq!(StandardBuddy::parse(label), Ok(*buddy));
    }
    assert_eq!(
        StandardBuddy::parse("unknown_shape"),
        Err(BuddyError::UnknownIconId("unknown_shape".into()))
    );

    assert_eq!(
        BuddyIconId::TOTAL_COUNT,
        BuddySpecies::ALL.len() + StandardBuddy::ALL.len() + DetectedAgentKind::ALL.len()
    );
    let expected_fitness_frenzy_picker = [
        BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Crypto),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Jumper),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Shiney),
        BuddyIconId::FitnessFrenzy(BuddySpecies::MrMelts),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Cake),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Caky3),
        BuddyIconId::FitnessFrenzy(BuddySpecies::MiniCoach),
    ];
    assert_eq!(
        IconPackId::FitnessFrenzy.icons(),
        &expected_fitness_frenzy_picker
    );
    for retired in [
        BuddySpecies::LilCoach,
        BuddySpecies::Bronze,
        BuddySpecies::Silver,
        BuddySpecies::Gold,
        BuddySpecies::Diamond,
    ] {
        let icon = BuddyIconId::FitnessFrenzy(retired);
        assert!(!IconPackId::FitnessFrenzy.icons().contains(&icon));
        assert_eq!(BuddyIconId::parse_wire_id(&icon.wire_id()), Ok(icon));
    }
    assert_eq!(
        IconPackId::CodeBuddyStandard.icons().len(),
        StandardBuddy::ALL.len()
    );

    let mut seen_picker_dense = HashSet::new();
    for pack in IconPackId::ALL {
        for &icon in pack.icons() {
            assert_eq!(icon.pack(), pack);
            assert!(icon.dense_index() < BuddyIconId::TOTAL_COUNT);
            assert!(seen_picker_dense.insert(icon.dense_index()));
            assert!(icon.frame_count() <= BUDDY_ANIMATION_FRAME_COUNT);
            let wire = icon.wire_id();
            assert_eq!(BuddyIconId::parse_wire_id(&wire), Ok(icon));
        }
    }
    assert_eq!(
        seen_picker_dense.len(),
        BuddySpecies::DEFAULT_ROTATION.len()
            + StandardBuddy::ALL.len()
            + DetectedAgentKind::ALL.len()
    );

    let mut seen_atlas_dense = HashSet::new();
    for &species in &BuddySpecies::ALL {
        let icon = BuddyIconId::FitnessFrenzy(species);
        assert!(icon.dense_index() < BuddyIconId::TOTAL_COUNT);
        assert!(seen_atlas_dense.insert(icon.dense_index()));
        assert_eq!(BuddyIconId::parse_wire_id(&icon.wire_id()), Ok(icon));
    }
    for &buddy in &StandardBuddy::ALL {
        let icon = BuddyIconId::CodeBuddyStandard(buddy);
        assert!(icon.dense_index() < BuddyIconId::TOTAL_COUNT);
        assert!(seen_atlas_dense.insert(icon.dense_index()));
    }
    for &agent in &DetectedAgentKind::ALL {
        let icon = BuddyIconId::Agent(agent);
        assert!(icon.dense_index() < BuddyIconId::TOTAL_COUNT);
        assert!(seen_atlas_dense.insert(icon.dense_index()));
    }
    assert_eq!(seen_atlas_dense.len(), BuddyIconId::TOTAL_COUNT);

    assert_eq!(
        BuddyIconId::parse_wire_id("no_colon"),
        Err(BuddyError::UnknownIconId("no_colon".into()))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("unknown_pack:squircle"),
        Err(BuddyError::UnknownIconPack("unknown_pack".into()))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("code_buddy_standard:nope"),
        Err(BuddyError::UnknownIconId("code_buddy_standard:nope".into()))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("fitness_frenzy:nope"),
        Err(BuddyError::UnknownIconId("fitness_frenzy:nope".into()))
    );
    Ok(())
}

#[test]
fn resolve_default_icon_uses_slot_index_and_session_context_seam() {
    let ctx = SessionIconContext {
        title: "claude-work",
        detected_agent: Some("claude"),
    };
    assert_eq!(
        IconPackId::FitnessFrenzy.resolve_default_icon(0, &ctx),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo)
    );
    assert_eq!(
        IconPackId::FitnessFrenzy.resolve_default_icon(2, &ctx),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Jumper)
    );
    assert_eq!(
        IconPackId::FitnessFrenzy.resolve_default_icon(7, &ctx),
        BuddyIconId::FitnessFrenzy(BuddySpecies::MiniCoach)
    );
    assert_eq!(
        IconPackId::FitnessFrenzy.resolve_default_icon(8, &ctx),
        BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo)
    );
    assert_eq!(
        IconPackId::CodeBuddyStandard.resolve_default_icon(0, &ctx),
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle)
    );
    assert_eq!(
        IconPackId::CodeBuddyStandard.resolve_default_icon(7, &ctx),
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost)
    );
    assert_eq!(
        IconPackId::CodeBuddyStandard.resolve_default_icon(8, &ctx),
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle)
    );
}

#[test]
fn live_pack_switch_reskins_non_overridden_sessions_respects_priority_and_updates_signature()
-> TestResult {
    let mut controller = build_controller_with_hosts()?;
    let local = HostId::new("local");
    let s1 = controller.create_session(&local, "one".into(), None)?;
    let s2 = controller.create_session(&local, "two".into(), None)?;
    let s3 = controller.create_session(&local, "three".into(), None)?;
    controller.set_session_status(s2, SessionStatus::NeedsAttention)?;

    let mut buddies = BuddyStateController::new();
    assert_eq!(buddies.active_pack(), IconPackId::FitnessFrenzy);

    buddies.set_icon_override(s2, BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond));
    buddies.set_custom_sprite(s3, 4, 4, vec![255u8; 4 * 4 * 4])?;

    assert!(!buddies.has_sprite_override(s1));
    assert!(buddies.has_sprite_override(s2));
    assert!(buddies.has_sprite_override(s3));

    let ff_views = buddies.project_buddies(&controller, 0);
    assert_eq!(
        ff_views[0].icon,
        BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo)
    );
    assert_eq!(
        ff_views[1].icon,
        BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond)
    );
    assert!(ff_views[2].custom_sprite.is_some());

    let ff_sig = buddies.frame_signature(&controller, 0);

    buddies.set_active_pack(IconPackId::CodeBuddyStandard);
    assert_eq!(buddies.active_pack(), IconPackId::CodeBuddyStandard);

    let std_views = buddies.project_buddies(&controller, 0);
    assert_eq!(
        std_views[0].icon,
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle)
    );
    assert_eq!(
        std_views[1].icon,
        BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond)
    );
    assert!(std_views[2].custom_sprite.is_some());

    let std_sig = buddies.frame_signature(&controller, 0);
    assert_ne!(ff_sig, std_sig);

    let reference_signature = |buddies: &BuddyStateController, now_ms: u64| -> u64 {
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
        let views = buddies.project_buddies(&controller, now_ms);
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
    for now_ms in [0, TYPING_FRAME_DURATION_MS, TYPING_FRAME_DURATION_MS * 3] {
        assert_eq!(
            buddies.frame_signature(&controller, now_ms),
            reference_signature(&buddies, now_ms)
        );
    }

    buddies.clear_sprite_override(s2);
    assert!(!buddies.has_sprite_override(s2));
    let after_clear = buddies.project_buddies(&controller, 0);
    assert_eq!(
        after_clear[1].icon,
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Pill)
    );

    buddies.set_note(s3, Some("keep me".into()))?;
    buddies.set_icon_override(s1, BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost));
    buddies.clear_all_sprite_overrides();
    assert!(!buddies.has_sprite_override(s1));
    assert!(!buddies.has_sprite_override(s3));
    assert_eq!(buddies.note_override(s3), Some("keep me"));
    let after_clear_all = buddies.project_buddies(&controller, 0);
    assert_eq!(
        after_clear_all[0].icon,
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle)
    );
    assert!(after_clear_all[2].custom_sprite.is_none());
    assert_eq!(
        after_clear_all[2].icon,
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Spark)
    );

    let orb = BuddyIconId::CodeBuddyStandard(StandardBuddy::Orbit);
    assert_eq!(frame_index_for_icon_at(orb, BuddyPose::Typing, 0), 0);
    assert_eq!(
        frame_index_for_icon_at(orb, BuddyPose::Typing, TYPING_FRAME_DURATION_MS),
        1
    );
    assert_eq!(
        frame_index_for_icon_session(orb, s2, BuddyPose::Typing, 0),
        1
    );
    Ok(())
}

#[test]
fn sessions_json_round_trips_cross_pack_buddy_icon_and_preserves_legacy_buddy_species_compat()
-> TestResult {
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();
    buddies.set_active_pack(IconPackId::CodeBuddyStandard);

    let _s1 = runtime.spawn_local_session("Default Standard".into(), None)?;
    let s2 = runtime.spawn_local_session("Pinned Standard".into(), None)?;
    let s3 = runtime.spawn_local_session("Pinned FF".into(), None)?;

    buddies.set_icon_override(s2, BuddyIconId::CodeBuddyStandard(StandardBuddy::Spark));
    buddies.set_icon_override(s3, BuddyIconId::FitnessFrenzy(BuddySpecies::Gold));

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    assert_eq!(captured.sessions[0].buddy_icon, None);
    assert_eq!(captured.sessions[0].buddy_species, None);
    assert_eq!(
        captured.sessions[1].buddy_icon,
        Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Spark))
    );
    assert_eq!(captured.sessions[1].buddy_species, None);
    assert_eq!(
        captured.sessions[2].buddy_icon,
        Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Gold))
    );
    assert_eq!(captured.sessions[2].buddy_species, Some(BuddySpecies::Gold));

    let json = serialize_sessions_state(&captured);
    assert!(json.contains("\"buddy_icon\":\"code_buddy_standard:spark\""));
    assert!(json.contains("\"buddy_icon\":\"fitness_frenzy:gold\""));
    let parsed = parse_sessions_state(&json)?;
    assert_eq!(parsed, captured);

    let mut restored_runtime = build_sim_runtime()?;
    let mut restored_buddies = BuddyStateController::new();
    restored_buddies.set_active_pack(IconPackId::CodeBuddyStandard);

    let r1 = restored_runtime.spawn_local_session("Default Standard".into(), None)?;
    let r2 = restored_runtime.spawn_local_session("Pinned Standard".into(), None)?;
    let r3 = restored_runtime.spawn_local_session("Pinned FF".into(), None)?;
    for (sid, saved) in [
        (r1, &parsed.sessions[0]),
        (r2, &parsed.sessions[1]),
        (r3, &parsed.sessions[2]),
    ] {
        apply_restored_session_metadata(&mut restored_runtime, &mut restored_buddies, sid, saved)?;
    }

    assert!(!restored_buddies.has_sprite_override(r1));
    assert_eq!(
        restored_buddies.icon_override(r2),
        Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Spark))
    );
    assert_eq!(
        restored_buddies.icon_override(r3),
        Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Gold))
    );

    let legacy_and_future = r#"{
        "version": 1,
        "sessions": [
            {"host_id": "local", "title": "Legacy", "buddy_species": "diamond", "active": true},
            {"host_id": "local", "title": "Future", "buddy_species": "gold", "buddy_icon": "future_pack:nebula", "active": false}
        ]
    }"#;
    let decoded = parse_sessions_state(legacy_and_future)?;
    assert_eq!(
        decoded.sessions[0].buddy_species,
        Some(BuddySpecies::Diamond)
    );
    assert_eq!(decoded.sessions[0].buddy_icon, None);
    assert_eq!(decoded.sessions[1].buddy_icon, None);
    assert_eq!(decoded.sessions[1].buddy_species, None);

    let mut legacy_runtime = build_sim_runtime()?;
    let mut legacy_buddies = BuddyStateController::new();
    legacy_buddies.set_active_pack(IconPackId::CodeBuddyStandard);
    let l1 = legacy_runtime.spawn_local_session("Legacy".into(), None)?;
    let l2 = legacy_runtime.spawn_local_session("Future".into(), None)?;
    apply_restored_session_metadata(
        &mut legacy_runtime,
        &mut legacy_buddies,
        l1,
        &decoded.sessions[0],
    )?;
    apply_restored_session_metadata(
        &mut legacy_runtime,
        &mut legacy_buddies,
        l2,
        &decoded.sessions[1],
    )?;
    assert_eq!(
        legacy_buddies.icon_override(l1),
        Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond))
    );
    assert!(!legacy_buddies.has_sprite_override(l2));

    let mixed = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: HostId::new("local"),
            title: "Mixed".into(),
            working_directory: None,
            linked_ticket_id: None,
            buddy_species: Some(BuddySpecies::Gold),
            buddy_icon: Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Orbit)),
            buddy_note: None,
            active: true,
            tmux_pane_id: None,
        }],
        sidebar_mode: code_buddy_core::SidebarMode::Expanded,
        dismissed_remote_panes: std::collections::BTreeMap::new(),
    };
    let mixed_roundtrip = parse_sessions_state(&serialize_sessions_state(&mixed))?;
    assert_eq!(mixed_roundtrip, mixed);
    let m1 = legacy_runtime.spawn_local_session("Mixed".into(), None)?;
    apply_restored_session_metadata(
        &mut legacy_runtime,
        &mut legacy_buddies,
        m1,
        &mixed_roundtrip.sessions[0],
    )?;
    assert_eq!(
        legacy_buddies.icon_override(m1),
        Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Orbit))
    );
    Ok(())
}

#[test]
fn mcp_set_buddy_sprite_supports_cross_pack_icon_validates_conflicts_and_preserves_schema()
-> TestResult {
    let mut controller = build_controller_with_hosts()?;
    let s1 = controller.create_session(&HostId::new("local"), "dev".into(), None)?;
    let mut buddies = BuddyStateController::new();

    let mut args = BTreeMap::new();
    args.insert("session_id".into(), JsonValue::Integer(1));
    args.insert(
        "icon".into(),
        JsonValue::String("code_buddy_standard:hex".into()),
    );
    let cmd = ControlCommand::from_tool_call("set_buddy_sprite", &JsonValue::Object(args))?;
    assert_eq!(
        cmd,
        ControlCommand::SetBuddySprite {
            session_id: s1,
            sprite: BuddySpriteCommand::Icon(BuddyIconId::CodeBuddyStandard(StandardBuddy::Hex)),
        }
    );
    let wire_name = cmd.tool_name();
    let wire_args = cmd.to_wire_params();
    assert_eq!(wire_name, "set_buddy_sprite");
    assert_eq!(ControlCommand::from_tool_call(wire_name, &wire_args)?, cmd);

    let mut conflicting = BTreeMap::new();
    conflicting.insert("session_id".into(), JsonValue::Integer(1));
    conflicting.insert("species".into(), JsonValue::String("mumbo".into()));
    conflicting.insert(
        "icon".into(),
        JsonValue::String("code_buddy_standard:hex".into()),
    );
    assert!(matches!(
        ControlCommand::from_tool_call("set_buddy_sprite", &JsonValue::Object(conflicting)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut invalid_icon = BTreeMap::new();
    invalid_icon.insert("session_id".into(), JsonValue::Integer(1));
    invalid_icon.insert("icon".into(), JsonValue::String("bad_pack:nope".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("set_buddy_sprite", &JsonValue::Object(invalid_icon)),
        Err(ControlError::InvalidParams { .. })
    ));

    let result = apply_buddy_sprite_command(
        &controller,
        &mut buddies,
        s1,
        BuddySpriteCommand::Icon(BuddyIconId::CodeBuddyStandard(StandardBuddy::Hex)),
    )?;
    let result_obj = result.as_object().ok_or("expected JSON object result")?;
    assert_eq!(
        result_obj.get("mode").and_then(|v| v.as_str()),
        Some("icon")
    );
    assert_eq!(
        result_obj.get("icon").and_then(|v| v.as_str()),
        Some("code_buddy_standard:hex")
    );

    let views = buddies.project_buddies(&controller, 0);
    let session = controller.session(s1).ok_or("missing session")?;
    let payload = serialize_session_payload(session, Some(s1), views.first());
    let payload_obj = payload.as_object().ok_or("expected session JSON object")?;
    assert_eq!(
        payload_obj.get("buddy_icon").and_then(|v| v.as_str()),
        Some("code_buddy_standard:hex")
    );
    assert_eq!(
        payload_obj.get("buddy_species").and_then(|v| v.as_str()),
        Some("mumbo")
    );

    let mut server = McpServer::new(
        McpPolicy::default(),
        code_buddy_core::SimControlServer::new_with_local_session()?,
    );
    let tools_line = server
        .handle_json_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .ok_or("expected tools/list response")?;
    assert!(tools_line.contains("\"icon\""));
    assert!(tools_line.contains("code_buddy_standard"));

    apply_buddy_sprite_command(&controller, &mut buddies, s1, BuddySpriteCommand::Clear)?;
    assert!(!buddies.has_sprite_override(s1));
    Ok(())
}
