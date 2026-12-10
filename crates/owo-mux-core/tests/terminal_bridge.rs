use owo_mux_core::{
    ActiveRunningPhase, AgentRegistry, BuddyId, CoreError, DEFAULT_BRIDGE_DEBOUNCE_MS,
    DEFAULT_BRIDGE_RECONNECT_INITIAL_MS, DEFAULT_BRIDGE_RECONNECT_MAX_MS,
    DEFAULT_BRIDGE_SLEEP_AFTER_SECS, DetectedAgentKind, HAPPY_TRANSIENT_DURATION_MS, HostId,
    MAX_BRIDGE_DEBOUNCE_MS, MAX_BRIDGE_RECONNECT_MAX_MS, MAX_BRIDGE_SLEEP_AFTER_SECS,
    MIN_BRIDGE_RECONNECT_INITIAL_MS, OWO_AVATAR_SUBTITLE_MAX_BYTES, OWO_PROTOCOL_FRAME_DELIMITER,
    OWO_PROTOCOL_MAX_COBS_BYTES, OWO_PROTOCOL_MAX_PAYLOAD_BYTES, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES,
    OWO_PROTOCOL_VERSION_V1, OWO_TIMER_MAX_DURATION_MS, OWO_USB_ESPRESSIF_VENDOR_ID,
    OWO_USB_SILABS_CP2102N_VENDOR_ID, OwOAvatarState, OwOFoleyClip, OwORgbMode, OwoMuxConfig,
    OwoWireFrameType, SerialPortCandidate, Session, SessionId, SessionStateDetector, SessionStatus,
    SessionTelemetry, SimTerminalBridge, TerminalBridgeConfig, TerminalBridgePort,
    TerminalBridgeProtocolError, TerminalBridgeSnapshot, TerminalBridgeUpdate,
    WireFrameStreamDecoder, advance_terminal_bridge_state, compute_crc16_ccitt_false,
    decode_canonical_cobs, derive_terminal_bridge_state, encode_avatar_set_frame,
    encode_canonical_cobs, encode_foley_play_frame, encode_hello_frame, encode_rgb_set_frame,
    encode_update_frames, pack_wire_frame, parse_json, parse_mcp_config, parse_tickets_config,
    select_terminal_serial_ports, truncate_subtitle_utf8, unpack_wire_frame,
    validate_hello_response_frame,
};

/// Builds a synthetic `Session` fixture with a sensitive-looking title to verify zero PII/path leakage.
fn make_session(id: u64, title: &str, status: SessionStatus) -> Session {
    Session {
        id: SessionId::new(id),
        title: title.to_string(),
        host_id: HostId::new("local"),
        working_directory: Some("/secret/private-repo/src/passwords.rs".to_string()),
        status,
        indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
        error_message: None,
        buddy_id: BuddyId::new(id),
        linked_ticket_id: None,
        unread_attention: status == SessionStatus::NeedsAttention,
        telemetry: SessionTelemetry::default(),
        detected_agent: DetectedAgentKind::default(),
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
    }
}

#[test]
fn config_defaults_fail_closed_and_parses_valid_toml() -> Result<(), CoreError> {
    let default_cfg = TerminalBridgeConfig::default();
    assert!(!default_cfg.enabled);
    assert_eq!(default_cfg.serial_port, None);
    assert!(default_cfg.foley_enabled);
    assert!(default_cfg.rgb_sync);
    assert_eq!(
        default_cfg.sleep_after_secs,
        DEFAULT_BRIDGE_SLEEP_AFTER_SECS
    );
    assert_eq!(default_cfg.debounce_ms, DEFAULT_BRIDGE_DEBOUNCE_MS);
    assert_eq!(
        default_cfg.reconnect_initial_ms,
        DEFAULT_BRIDGE_RECONNECT_INITIAL_MS
    );
    assert_eq!(
        default_cfg.reconnect_max_ms,
        DEFAULT_BRIDGE_RECONNECT_MAX_MS
    );

    let empty_parsed = TerminalBridgeConfig::parse_toml("")?;
    assert_eq!(empty_parsed, default_cfg);

    let toml_source = r#"
[local]
id = "local"
label = "Local"

[terminal_bridge]
enabled = true
serial_port = "/dev/cu.usbmodem14101"
foley_enabled = false
rgb_sync = true
sleep_after_secs = 900
debounce_ms = 200
reconnect_initial_ms = 500
reconnect_max_ms = 10000

[mcp]
allow_orchestrate = false

[agents.mybot]
command = "mybot"
"#;

    let parsed = TerminalBridgeConfig::parse_toml(toml_source)?;
    assert!(parsed.enabled);
    assert_eq!(parsed.serial_port.as_deref(), Some("/dev/cu.usbmodem14101"));
    assert!(!parsed.foley_enabled);
    assert!(parsed.rgb_sync);
    assert_eq!(parsed.sleep_after_secs, 900);
    assert_eq!(parsed.debounce_ms, 200);
    assert_eq!(parsed.reconnect_initial_ms, 500);
    assert_eq!(parsed.reconnect_max_ms, 10_000);

    let host_cfg = OwoMuxConfig::parse_toml(toml_source)?;
    assert_eq!(host_cfg.resolved_local_host().id.as_str(), "local");
    let tickets_cfg = parse_tickets_config(toml_source)?;
    assert!(tickets_cfg.agents.get("mybot").is_some());
    let agent_registry = AgentRegistry::parse_toml(toml_source)?;
    assert!(agent_registry.get("mybot").is_some());
    let mcp_cfg = parse_mcp_config(toml_source)?;
    assert_eq!(mcp_cfg.allow_orchestrate, Some(false));
    Ok(())
}

#[test]
fn config_rejects_invalid_keys_bounds_and_unsafe_serial_paths() {
    let cases = [
        "[terminal_bridge]\nunknown_key = true\n",
        "[terminal_bridge]\nenabled = true\nenabled = false\n",
        "[terminal_bridge]\nenabled = true\n[terminal_bridge]\nrgb_sync = false\n",
        "[terminal_bridge\nenabled = true\n",
        "[[terminal_bridge]]\nenabled = true\n",
        "[terminal_bridge]\nenabled = \"yes\"\n",
        "[terminal_bridge]\nsleep_after_secs = 0\n",
        &format!(
            "[terminal_bridge]\nsleep_after_secs = {}\n",
            MAX_BRIDGE_SLEEP_AFTER_SECS + 1
        ),
        &format!(
            "[terminal_bridge]\ndebounce_ms = {}\n",
            MAX_BRIDGE_DEBOUNCE_MS + 1
        ),
        &format!(
            "[terminal_bridge]\nreconnect_initial_ms = {}\n",
            MIN_BRIDGE_RECONNECT_INITIAL_MS - 1
        ),
        "[terminal_bridge]\nreconnect_initial_ms = 5000\nreconnect_max_ms = 2000\n",
        &format!(
            "[terminal_bridge]\nreconnect_max_ms = {}\n",
            MAX_BRIDGE_RECONNECT_MAX_MS + 1
        ),
        "[terminal_bridge]\nserial_port = \"\"\n",
        "[terminal_bridge]\nserial_port = \"cu.usbmodem14101\"\n",
        "[terminal_bridge]\nserial_port = \"/dev/../etc/passwd\"\n",
        "[terminal_bridge]\nserial_port = \"/dev/cu.usbmodem\\n1\"\n",
    ];

    for bad_toml in cases {
        assert!(
            TerminalBridgeConfig::parse_toml(bad_toml).is_err(),
            "expected config rejection for:\n{bad_toml}"
        );
    }
}

#[test]
fn crc16_and_canonical_cobs_match_owo_terminal_protocol_vectors() -> Result<(), CoreError> {
    assert_eq!(compute_crc16_ccitt_false(b"123456789"), 0x29B1);
    assert_eq!(compute_crc16_ccitt_false(b""), 0xFFFF);

    let empty_encoded = encode_canonical_cobs(b"");
    assert_eq!(empty_encoded, vec![0x01]);
    let empty_decoded = decode_canonical_cobs(&empty_encoded, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES)?;
    assert!(empty_decoded.is_empty());

    let mut block254 = Vec::with_capacity(254);
    for i in 0..254_usize {
        block254.push(((i % 250) + 1) as u8);
    }
    let encoded_254 = encode_canonical_cobs(&block254);
    assert_eq!(encoded_254.len(), 255);
    assert_eq!(encoded_254[0], 0xFF);
    assert!(!encoded_254.contains(&0x00));
    let decoded_254 = decode_canonical_cobs(&encoded_254, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES)?;
    assert_eq!(decoded_254, block254);

    let mut mixed = Vec::with_capacity(600);
    for i in 0..600_usize {
        mixed.push(if i % 70 == 0 {
            0x00
        } else {
            ((i % 250) + 1) as u8
        });
    }
    let encoded_mixed = encode_canonical_cobs(&mixed);
    assert!(!encoded_mixed.contains(&0x00));
    let decoded_mixed = decode_canonical_cobs(&encoded_mixed, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES)?;
    assert_eq!(decoded_mixed, mixed);

    assert_eq!(
        decode_canonical_cobs(&[0x03, 0x11, 0x00, 0x22], OWO_PROTOCOL_MAX_RAW_FRAME_BYTES),
        Err(TerminalBridgeProtocolError::Framing)
    );
    assert_eq!(
        decode_canonical_cobs(&[0x06, 0x11, 0x22], OWO_PROTOCOL_MAX_RAW_FRAME_BYTES),
        Err(TerminalBridgeProtocolError::Framing)
    );
    assert_eq!(
        decode_canonical_cobs(&[], OWO_PROTOCOL_MAX_RAW_FRAME_BYTES),
        Err(TerminalBridgeProtocolError::Framing)
    );
    Ok(())
}

#[test]
fn wire_frame_packing_matches_protocol_ts_golden_vector_and_enforces_bounds()
-> Result<(), CoreError> {
    let wire = pack_wire_frame(OwoWireFrameType::Command, 0x1234, br#"{"cmd":"hello"}"#)?;
    let expected_golden: &[u8] = &[
        22, 1, 1, 18, 52, 123, 34, 99, 109, 100, 34, 58, 34, 104, 101, 108, 108, 111, 34, 125, 120,
        46, 0,
    ];
    assert_eq!(wire, expected_golden);
    assert_eq!(wire.last().copied(), Some(OWO_PROTOCOL_FRAME_DELIMITER));

    let without_delim = &wire[..wire.len() - 1];
    let unpacked = unpack_wire_frame(without_delim)?;
    assert_eq!(unpacked.version, OWO_PROTOCOL_VERSION_V1);
    assert_eq!(unpacked.frame_type, OwoWireFrameType::Command);
    assert_eq!(unpacked.sequence_id, 0x1234);
    assert_eq!(unpacked.payload, br#"{"cmd":"hello"}"#);

    let mut corrupted = without_delim.to_vec();
    corrupted[4] ^= 0x01;
    assert_eq!(
        unpack_wire_frame(&corrupted),
        Err(TerminalBridgeProtocolError::CrcMismatch)
    );

    let mut bad_version_raw = vec![0x02, OwoWireFrameType::Command as u8, 0x00, 0x01];
    let bad_crc = compute_crc16_ccitt_false(&bad_version_raw);
    bad_version_raw.extend_from_slice(&bad_crc.to_be_bytes());
    let bad_version_cobs = encode_canonical_cobs(&bad_version_raw);
    assert_eq!(
        unpack_wire_frame(&bad_version_cobs),
        Err(TerminalBridgeProtocolError::UnsupportedVersion(0x02))
    );

    let max_payload = vec![b'A'; OWO_PROTOCOL_MAX_PAYLOAD_BYTES];
    let max_wire = pack_wire_frame(OwoWireFrameType::Command, 1, &max_payload)?;
    assert!(max_wire.len() - 1 <= OWO_PROTOCOL_MAX_COBS_BYTES);

    let oversized = vec![b'A'; OWO_PROTOCOL_MAX_PAYLOAD_BYTES + 1];
    assert_eq!(
        pack_wire_frame(OwoWireFrameType::Command, 2, &oversized),
        Err(TerminalBridgeProtocolError::PayloadTooLarge)
    );

    let mut decoder = WireFrameStreamDecoder::new();
    let frame_a = encode_hello_frame(7)?;
    let mut stream = vec![0x00, 0x00];
    stream.extend(std::iter::repeat_n(
        0x22_u8,
        OWO_PROTOCOL_MAX_COBS_BYTES + 20,
    ));
    stream.push(0x00);
    stream.extend_from_slice(&frame_a);
    let results = decoder.feed(&stream);
    assert_eq!(results.len(), 2);
    assert_eq!(
        results[0],
        Err(TerminalBridgeProtocolError::PayloadTooLarge)
    );
    let decoded_a = results[1].clone()?;
    assert_eq!(decoded_a.sequence_id, 7);
    assert_eq!(decoded_a.payload, br#"{"cmd":"hello"}"#);
    Ok(())
}

#[test]
fn command_encoders_emit_valid_protocol_v1_json_and_truncate_utf8_subtitles()
-> Result<(), CoreError> {
    let long_utf8 = "🦀".repeat(20);
    let truncated = truncate_subtitle_utf8(&long_utf8, OWO_AVATAR_SUBTITLE_MAX_BYTES);
    assert!(truncated.len() <= OWO_AVATAR_SUBTITLE_MAX_BYTES);
    assert_eq!(truncated.chars().count(), 16);

    let avatar_wire = encode_avatar_set_frame(
        10,
        OwOAvatarState::Thinking,
        &long_utf8,
        0,
        Some(OwOFoleyClip::PulseThink),
    )?;
    let avatar_frame = unpack_wire_frame(&avatar_wire[..avatar_wire.len() - 1])?;
    let avatar_json = parse_json(
        std::str::from_utf8(&avatar_frame.payload)
            .map_err(|err| CoreError::backend("utf8", err.to_string()))?,
    )
    .map_err(|err| CoreError::backend("json", err.to_string()))?;
    assert_eq!(
        avatar_json.get("cmd").and_then(|v| v.as_str()),
        Some("avatar.set")
    );
    assert_eq!(
        avatar_json.get("state").and_then(|v| v.as_str()),
        Some("thinking")
    );
    assert_eq!(
        avatar_json.get("foley").and_then(|v| v.as_str()),
        Some("pulse_think")
    );
    assert!(
        avatar_json
            .get("subtitle")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.len() <= OWO_AVATAR_SUBTITLE_MAX_BYTES)
    );

    assert!(
        encode_avatar_set_frame(
            15,
            OwOAvatarState::Happy,
            "Done",
            OWO_TIMER_MAX_DURATION_MS + 1,
            None,
        )
        .is_err()
    );

    let foley_wire = encode_foley_play_frame(11, OwOFoleyClip::DingHappy, Some(80))?;
    let foley_frame = unpack_wire_frame(&foley_wire[..foley_wire.len() - 1])?;
    let foley_json = parse_json(
        std::str::from_utf8(&foley_frame.payload)
            .map_err(|err| CoreError::backend("utf8", err.to_string()))?,
    )
    .map_err(|err| CoreError::backend("json", err.to_string()))?;
    assert_eq!(
        foley_json.get("cmd").and_then(|v| v.as_str()),
        Some("foley.play")
    );
    assert_eq!(
        foley_json.get("clip_id").and_then(|v| v.as_str()),
        Some("ding_happy")
    );
    assert_eq!(foley_json.get("volume").and_then(|v| v.as_u64()), Some(80));
    assert!(encode_foley_play_frame(12, OwOFoleyClip::ToneAlert, Some(101)).is_err());

    let rgb_wire = encode_rgb_set_frame(13, OwORgbMode::Solid, Some("#FF6A5C"), None, None)?;
    let rgb_frame = unpack_wire_frame(&rgb_wire[..rgb_wire.len() - 1])?;
    let rgb_json = parse_json(
        std::str::from_utf8(&rgb_frame.payload)
            .map_err(|err| CoreError::backend("utf8", err.to_string()))?,
    )
    .map_err(|err| CoreError::backend("json", err.to_string()))?;
    assert_eq!(
        rgb_json.get("cmd").and_then(|v| v.as_str()),
        Some("rgb.set")
    );
    assert_eq!(rgb_json.get("mode").and_then(|v| v.as_str()), Some("solid"));
    assert_eq!(
        rgb_json.get("color").and_then(|v| v.as_str()),
        Some("#FF6A5C")
    );
    assert!(encode_rgb_set_frame(14, OwORgbMode::Solid, Some("not-a-hex"), None, None).is_err());

    let update = TerminalBridgeUpdate {
        state: OwOAvatarState::Alert,
        subtitle: "1 error".to_string(),
        duration_ms: 0,
        foley: Some(OwOFoleyClip::ToneAlert),
        rgb_hex: "#FF6A5C",
    };
    let mut seq = 1_u16;
    let all_frames = encode_update_frames(&update, &TerminalBridgeConfig::default(), &mut seq)?;
    assert_eq!(all_frames.len(), 3);
    assert_eq!(seq, 4);

    let silent_no_rgb = TerminalBridgeConfig {
        foley_enabled: false,
        rgb_sync: false,
        ..TerminalBridgeConfig::default()
    };
    let avatar_only = encode_update_frames(&update, &silent_no_rgb, &mut seq)?;
    assert_eq!(avatar_only.len(), 1);
    Ok(())
}

#[test]
fn state_aggregation_enforces_priority_privacy_dedup_happy_and_sleep_transitions()
-> Result<(), CoreError> {
    let mut snap = TerminalBridgeSnapshot::with_sleep_after_secs(10);

    let s1_err = make_session(1, "secret-repo-name/auth.rs", SessionStatus::Error);
    let s2_attn = make_session(2, "private-client-project", SessionStatus::NeedsAttention);
    let s3_run = make_session(3, "top-secret-prompt", SessionStatus::Running);
    let (next, update) = advance_terminal_bridge_state(
        &[s1_err, s2_attn.clone(), s3_run.clone()],
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        1_000,
        &snap,
    );
    snap = next;
    let err_update = update.ok_or_else(|| CoreError::backend("test", "expected alert update"))?;
    assert_eq!(err_update.state, OwOAvatarState::Alert);
    assert_eq!(err_update.foley, Some(OwOFoleyClip::ToneAlert));
    assert_eq!(err_update.rgb_hex, "#FF6A5C");
    assert!(!err_update.subtitle.contains("secret"));
    assert!(!err_update.subtitle.contains("private"));
    assert!(err_update.subtitle.len() <= OWO_AVATAR_SUBTITLE_MAX_BYTES);

    assert_eq!(
        derive_terminal_bridge_state(
            &[
                make_session(1, "secret-repo-name/auth.rs", SessionStatus::Error),
                s2_attn.clone(),
                s3_run.clone(),
            ],
            Some(SessionId::new(3)),
            2_000,
            &snap,
        ),
        None
    );

    let s4_run = make_session(4, "other-secret-file.rs", SessionStatus::Running);
    let (next, update) = advance_terminal_bridge_state(
        &[s2_attn, s3_run.clone(), s4_run],
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        3_000,
        &snap,
    );
    snap = next;
    let attn_update =
        update.ok_or_else(|| CoreError::backend("test", "expected needs attention update"))?;
    assert_eq!(attn_update.state, OwOAvatarState::Alert);
    assert_eq!(attn_update.foley, Some(OwOFoleyClip::ChimeSoft));
    assert_eq!(attn_update.rgb_hex, "#E3B341");
    assert_eq!(attn_update.subtitle, "2 working · 1 needs attention");

    let (next, update) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_run),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Thinking,
        4_000,
        &snap,
    );
    snap = next;
    let thinking_update =
        update.ok_or_else(|| CoreError::backend("test", "expected thinking update"))?;
    assert_eq!(thinking_update.state, OwOAvatarState::Thinking);
    assert_eq!(thinking_update.foley, Some(OwOFoleyClip::PulseThink));
    assert_eq!(thinking_update.rgb_hex, "#39C5CF");

    let (next, update) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_run),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        5_000,
        &snap,
    );
    snap = next;
    let working_update =
        update.ok_or_else(|| CoreError::backend("test", "expected working update"))?;
    assert_eq!(working_update.state, OwOAvatarState::Working);
    assert_eq!(working_update.foley, None);
    assert_eq!(working_update.rgb_hex, "#E3B341");
    assert_eq!(working_update.subtitle, "1 working");

    let s3_stopped = make_session(3, "top-secret-prompt", SessionStatus::Stopped);
    let (next, update) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        6_000,
        &snap,
    );
    snap = next;
    let happy_update = update.ok_or_else(|| CoreError::backend("test", "expected happy update"))?;
    assert_eq!(happy_update.state, OwOAvatarState::Happy);
    assert_eq!(happy_update.foley, Some(OwOFoleyClip::DingHappy));
    assert_eq!(happy_update.rgb_hex, "#56D364");
    assert_eq!(happy_update.duration_ms, HAPPY_TRANSIENT_DURATION_MS as u32);
    assert_eq!(
        snap.next_deadline_ms(),
        Some(6_000 + HAPPY_TRANSIENT_DURATION_MS)
    );

    let (next, during_happy) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        8_000,
        &snap,
    );
    snap = next;
    assert_eq!(during_happy, None);

    let (next, idle_after_happy) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        6_000 + HAPPY_TRANSIENT_DURATION_MS,
        &snap,
    );
    snap = next;
    let idle_update =
        idle_after_happy.ok_or_else(|| CoreError::backend("test", "expected idle update"))?;
    assert_eq!(idle_update.state, OwOAvatarState::Idle);
    assert_eq!(idle_update.foley, None);
    assert_eq!(idle_update.rgb_hex, "#7C5CFF");
    assert_eq!(snap.next_deadline_ms(), Some(16_000));

    let (next, still_idle) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        15_999,
        &snap,
    );
    snap = next;
    assert_eq!(still_idle, None);

    let (next, sleeping) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        16_000,
        &snap,
    );
    snap = next;
    let sleep_update =
        sleeping.ok_or_else(|| CoreError::backend("test", "expected sleeping update"))?;
    assert_eq!(sleep_update.state, OwOAvatarState::Sleeping);
    assert_eq!(sleep_update.foley, Some(OwOFoleyClip::WhooshSleep));
    assert_eq!(sleep_update.rgb_hex, "#282A5C");
    assert_eq!(snap.next_deadline_ms(), None);

    let (_next, still_sleeping) = advance_terminal_bridge_state(
        std::slice::from_ref(&s3_stopped),
        Some(SessionId::new(3)),
        ActiveRunningPhase::Working,
        99_000,
        &snap,
    );
    assert_eq!(still_sleeping, None);
    Ok(())
}

#[test]
fn serial_port_selection_filters_espressif_port2_and_excludes_cp2102n_port3() {
    let candidates = vec![
        SerialPortCandidate {
            path: "/dev/cu.Bluetooth-Incoming-Port".to_string(),
            vendor_id: None,
        },
        SerialPortCandidate {
            path: "/dev/cu.SLAB_USBtoUART".to_string(),
            vendor_id: Some(OWO_USB_SILABS_CP2102N_VENDOR_ID),
        },
        SerialPortCandidate {
            path: "/dev/tty.usbmodem14101".to_string(),
            vendor_id: Some(OWO_USB_ESPRESSIF_VENDOR_ID),
        },
        SerialPortCandidate {
            path: "/dev/cu.usbmodem14101".to_string(),
            vendor_id: Some(OWO_USB_ESPRESSIF_VENDOR_ID),
        },
    ];

    let auto = select_terminal_serial_ports(&candidates, None);
    assert_eq!(auto, vec!["/dev/cu.usbmodem14101".to_string()]);

    let explicit = select_terminal_serial_ports(&candidates, Some("/dev/cu.custom-device"));
    assert_eq!(
        explicit,
        vec![
            "/dev/cu.custom-device".to_string(),
            "/dev/cu.usbmodem14101".to_string(),
        ]
    );
}

#[test]
fn sim_terminal_bridge_records_wire_frames_and_recovers_from_disconnect_errors()
-> Result<(), CoreError> {
    let mut sim = SimTerminalBridge::new(TerminalBridgeConfig {
        enabled: true,
        ..TerminalBridgeConfig::default()
    });
    assert!(!sim.is_connected());

    let update_idle = TerminalBridgeUpdate {
        state: OwOAvatarState::Idle,
        subtitle: "Ready".to_string(),
        duration_ms: 0,
        foley: None,
        rgb_hex: "#7C5CFF",
    };
    sim.send_update(&update_idle)?;
    assert!(sim.is_connected());
    assert_eq!(sim.reconnect_count(), 1);
    assert_eq!(sim.sent_updates().len(), 1);
    assert_eq!(sim.sent_wire_frames().len(), 2);

    sim.inject_next_error("usb cable unplugged");
    let update_work = TerminalBridgeUpdate {
        state: OwOAvatarState::Working,
        subtitle: "1 working".to_string(),
        duration_ms: 0,
        foley: None,
        rgb_hex: "#E3B341",
    };
    assert!(sim.send_update(&update_work).is_err());
    assert!(!sim.is_connected());
    assert_eq!(sim.disconnect_count(), 1);

    sim.send_update(&update_work)?;
    assert!(sim.is_connected());
    assert_eq!(sim.reconnect_count(), 2);
    assert_eq!(sim.sent_updates().len(), 2);

    for wire in sim.sent_wire_frames() {
        assert_eq!(wire.last().copied(), Some(OWO_PROTOCOL_FRAME_DELIMITER));
        let unpacked = unpack_wire_frame(&wire[..wire.len() - 1])?;
        let text = std::str::from_utf8(&unpacked.payload)
            .map_err(|err| CoreError::backend("utf8", err.to_string()))?;
        let obj = parse_json(text).map_err(|err| CoreError::backend("json", err.to_string()))?;
        assert!(obj.get("cmd").and_then(|v| v.as_str()).is_some());
    }

    let ack_wire = pack_wire_frame(
        OwoWireFrameType::Response,
        42,
        br#"{"ok":true,"cmd":"hello","code":0,"protocol_version":1,"hw_rev":"S1-Audio V3"}"#,
    )?;
    let ack_frame = unpack_wire_frame(&ack_wire[..ack_wire.len() - 1])?;
    validate_hello_response_frame(&ack_frame, 42)?;
    assert!(validate_hello_response_frame(&ack_frame, 99).is_err());

    let mut detector = SessionStateDetector::new(true);
    assert!(!detector.is_thinking_grace(1_000));
    detector.on_output_bytes(64, 950);
    detector.on_user_input(b"explain this\r", 1_000);
    assert!(detector.is_thinking_grace(1_500));
    detector.on_output_bytes(64, 1_600);
    assert!(!detector.is_thinking_grace(1_700));
    assert!(!detector.is_thinking_grace(10_000));
    Ok(())
}
