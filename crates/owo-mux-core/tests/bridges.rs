use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use owo_mux_core::{
    AddonHandoffAction, AppSettings, BridgesConfig, CockpitController, Host, HostId,
    MAX_SPEAK_RESPONSE_BYTES, MAX_USAGE_CACHE_FILE_BYTES, OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX,
    OWO_TOKEN_IDLE_HEX, OWO_TOKEN_WORKING_HEX, OwOAddonId, PanelSlot, RightDrawerTab,
    RightDrawerVisibility, SPEAK_SOCKET_IO_TIMEOUT_MS, SimSpeakBridge, SpeakBridgeError,
    SpeakBridgePort, SpeakSpeaker, SpeakStatus, SpeakTranscriptDetail, SpeakTranscriptMode,
    SpeakTranscriptSegment, SpeakTranscriptSummary, UnixSpeakBridgeClient, UsageCacheState,
    check_speak_peer_euid, default_speak_socket_candidates, detect_layout_preset,
    load_usage_cache_from_env, pace_state_token_hex, parse_app_settings, parse_usage_tsv,
    resolve_addon_handoff, resolve_owo_home_from_env, serialize_app_settings,
    show_addons_plus_button, usage_cache_candidate_paths_with_env, validate_speak_transcript_id,
    visible_right_drawer_tabs,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static SHORT_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Short test directory under `CARGO_TARGET_TMPDIR` keeping Unix domain socket paths well below
/// macOS's 104-byte `sun_path` limit without touching `/tmp` or hardcoding machine paths.
struct ShortSocketDir {
    path: PathBuf,
}

impl ShortSocketDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("m224");
        fs::create_dir_all(&base)?;
        let seq = SHORT_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = base.join(format!("{tag}-{pid}-{seq}"));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o700))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShortSocketDir {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn bridges_config_defaults_fail_closed_and_parse_valid_toml() -> TestResult {
    let default_cfg = BridgesConfig::default();
    assert!(!default_cfg.speak_transcripts_tab);
    assert!(default_cfg.usage_pill_enabled);
    assert!(!default_cfg.hide_uninstalled_addons);
    assert_eq!(default_cfg.speak_socket_path, None);
    assert_eq!(default_cfg.usage_tsv_path, None);

    let parsed = BridgesConfig::parse_toml(
        r#"
        [local]
        label = "Local"

        [ui]
        hide_uninstalled_addons = true

        [bridges]
        speak_transcripts_tab = true
        harness_usage_pill = false
        speak_socket_path = "~/Library/Application Support/owo/speak/control.sock"
        usage_tsv_path = "~/.owo/cache/usage.txt"
        "#,
    )?;
    assert!(parsed.speak_transcripts_tab);
    assert!(!parsed.usage_pill_enabled);
    assert!(parsed.hide_uninstalled_addons);
    assert_eq!(
        parsed.speak_socket_path.as_deref(),
        Some("~/Library/Application Support/owo/speak/control.sock")
    );
    assert_eq!(
        parsed.usage_tsv_path.as_deref(),
        Some("~/.owo/cache/usage.txt")
    );

    let alias_parsed = BridgesConfig::parse_toml(
        r#"
        [bridges]
        usage_pill_enabled = false
        "#,
    )?;
    assert!(!alias_parsed.usage_pill_enabled);
    assert!(!alias_parsed.speak_transcripts_tab);
    Ok(())
}

#[test]
fn bridges_config_rejects_unknown_keys_duplicates_and_unsafe_paths() {
    assert!(BridgesConfig::parse_toml("[bridges]\nunknown_key = true\n").is_err());
    assert!(
        BridgesConfig::parse_toml(
            "[bridges]\nspeak_transcripts_tab = true\n[bridges]\nspeak_transcripts_tab = false\n"
        )
        .is_err()
    );
    assert!(BridgesConfig::parse_toml("[[bridges]]\nspeak_transcripts_tab = true\n").is_err());
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/tmp/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/TMP/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"//tmp/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/Private/Tmp/evil.sock\"\n")
            .is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"../escape.sock\"\n").is_err()
    );
    assert!(BridgesConfig::parse_toml("[bridges]\nusage_tsv_path = \"/tmp/usage.txt\"\n").is_err());
    assert!(
        BridgesConfig::parse_toml(
            "[bridges]\nharness_usage_pill = true\nusage_pill_enabled = false\n"
        )
        .is_err()
    );
}

#[test]
fn app_settings_persists_hide_uninstalled_addons_and_speak_transcripts_tab() -> TestResult {
    let defaults = AppSettings::default();
    assert!(!defaults.hide_uninstalled_addons);
    assert!(!defaults.speak_transcripts_tab);

    let custom = AppSettings {
        hide_uninstalled_addons: true,
        speak_transcripts_tab: true,
        ..AppSettings::default()
    };
    let encoded = serialize_app_settings(&custom);
    let decoded = parse_app_settings(&encoded)?;
    assert!(decoded.hide_uninstalled_addons);
    assert!(decoded.speak_transcripts_tab);

    let legacy_json = r#"{"version":1}"#;
    let legacy_decoded = parse_app_settings(legacy_json)?;
    assert!(!legacy_decoded.hide_uninstalled_addons);
    assert!(!legacy_decoded.speak_transcripts_tab);
    Ok(())
}

#[test]
fn addon_id_enum_generates_strict_urls_brew_commands_and_rejects_injection() -> TestResult {
    assert_eq!(OwOAddonId::parse("speak")?, OwOAddonId::Speak);
    assert_eq!(OwOAddonId::parse("control")?, OwOAddonId::Control);
    assert_eq!(OwOAddonId::parse("hardware")?, OwOAddonId::Hardware);
    assert_eq!(OwOAddonId::parse("harness")?, OwOAddonId::Harness);

    for bad in [
        "",
        "unknown",
        "speak; rm -rf /",
        "speak$(whoami)",
        "speak&foo=bar",
        "../speak",
        "speak\n",
        "speak`id`",
    ] {
        assert!(OwOAddonId::parse(bad).is_err(), "must reject `{bad}`");
    }

    for addon in OwOAddonId::ALL {
        let url = addon.control_install_url();
        assert!(url.starts_with("owocontrol://install?component="));
        assert!(url.ends_with(addon.slug()));
        let brew = addon.brew_install_command();
        assert!(brew.starts_with("brew install "));
        assert!(!brew.contains('\n'));
        assert!(!brew.contains('\r'));
        assert!(!addon.trust_badge().is_empty());
        assert!(!addon.airgap_instructions().is_empty());
    }

    assert_eq!(
        resolve_addon_handoff(OwOAddonId::Speak, true),
        AddonHandoffAction::OpenOwOControl {
            url: "owocontrol://install?component=speak",
        }
    );
    assert_eq!(
        resolve_addon_handoff(OwOAddonId::Speak, false),
        AddonHandoffAction::LocalInstallSheet {
            addon: OwOAddonId::Speak,
            brew_command: OwOAddonId::Speak.brew_install_command(),
            airgap_instructions: OwOAddonId::Speak.airgap_instructions(),
        }
    );
    Ok(())
}

#[test]
fn right_drawer_tab_visibility_and_controller_three_tab_mutual_exclusion() -> TestResult {
    let default_vis = RightDrawerVisibility {
        speak_transcripts_enabled: false,
        hide_uninstalled_addons: false,
    };
    assert_eq!(
        visible_right_drawer_tabs(default_vis),
        &[RightDrawerTab::Tickets, RightDrawerTab::Artifact]
    );
    assert!(show_addons_plus_button(default_vis));

    let enabled_vis = RightDrawerVisibility {
        speak_transcripts_enabled: true,
        hide_uninstalled_addons: false,
    };
    assert_eq!(
        visible_right_drawer_tabs(enabled_vis),
        &[
            RightDrawerTab::Tickets,
            RightDrawerTab::Artifact,
            RightDrawerTab::Transcripts,
        ]
    );

    let purist_vis = RightDrawerVisibility {
        speak_transcripts_enabled: false,
        hide_uninstalled_addons: true,
    };
    assert_eq!(
        visible_right_drawer_tabs(purist_vis),
        &[RightDrawerTab::Tickets, RightDrawerTab::Artifact]
    );
    assert!(!show_addons_plus_button(purist_vis));

    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    assert!(!controller.is_panel_visible(PanelSlot::Transcripts));
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Tickets)
    );

    controller.select_right_drawer_tab(RightDrawerTab::Transcripts)?;
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Transcripts)
    );
    assert_eq!(detect_layout_preset(&controller), None);
    assert!(controller.is_panel_visible(PanelSlot::Transcripts));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));

    assert_eq!(controller.toggle_right_drawer()?, None);
    assert!(!controller.is_panel_visible(PanelSlot::Transcripts));
    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Transcripts)
    );

    assert_eq!(controller.toggle_right_drawer()?, None);
    controller.reset_last_right_drawer_tab_if_transcripts();
    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Tickets)
    );
    Ok(())
}

#[test]
fn speak_transcript_id_validation_and_default_socket_candidates() -> TestResult {
    validate_speak_transcript_id("meeting-2026-12-03_01.rec")?;
    for bad in [
        "",
        ".hidden",
        "a..b",
        "../etc/passwd",
        "foo/bar",
        "foo\nbar",
        "index",
        "INDEX.ENC",
        &"a".repeat(129),
    ] {
        assert!(
            validate_speak_transcript_id(bad).is_err(),
            "must reject `{bad}`"
        );
    }

    let candidates = default_speak_socket_candidates(Path::new("/opt/owo-test-home"));
    assert_eq!(
        candidates[0],
        Path::new("/opt/owo-test-home/Library/Application Support/owo/speak/control.sock")
    );
    assert_eq!(
        candidates[1],
        Path::new("/opt/owo-test-home/Library/Application Support/owo-speak/control.sock")
    );
    const {
        assert!(SPEAK_SOCKET_IO_TIMEOUT_MS <= 500);
        assert!(MAX_SPEAK_RESPONSE_BYTES == 1024 * 1024);
    }

    check_speak_peer_euid(501, 501)?;
    assert!(matches!(
        check_speak_peer_euid(502, 501),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));
    Ok(())
}

#[test]
fn unix_speak_client_enforces_lstat_0600_getpeereid_bounds_and_round_trips_mock_server()
-> TestResult {
    let dir = ShortSocketDir::new("spk")?;

    let missing_client = UnixSpeakBridgeClient::new(vec![dir.path().join("missing.sock")]);
    assert!(matches!(
        missing_client.fetch_status(),
        Err(SpeakBridgeError::Unavailable(_))
    ));

    let tmp_client = UnixSpeakBridgeClient::new(vec![PathBuf::from("/tmp/owo-speak-bad.sock")]);
    assert!(matches!(
        tmp_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let regular = dir.path().join("reg.sock");
    fs::write(&regular, b"not-a-socket")?;
    let reg_client = UnixSpeakBridgeClient::new(vec![regular]);
    assert!(matches!(
        reg_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let target = dir.path().join("target.sock");
    fs::write(&target, b"decoy")?;
    let link = dir.path().join("sym.sock");
    symlink(&target, &link)?;
    let sym_client = UnixSpeakBridgeClient::new(vec![link]);
    assert!(matches!(
        sym_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let bad_mode_sock = dir.path().join("badm.sock");
    let _bad_listener = UnixListener::bind(&bad_mode_sock)?;
    fs::set_permissions(&bad_mode_sock, Permissions::from_mode(0o644))?;
    let bad_mode_client = UnixSpeakBridgeClient::new(vec![bad_mode_sock]);
    assert!(matches!(
        bad_mode_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let bad_parent = dir.path().join("wdir");
    fs::create_dir(&bad_parent)?;
    let bad_parent_sock = bad_parent.join("c.sock");
    let _bp_listener = UnixListener::bind(&bad_parent_sock)?;
    fs::set_permissions(&bad_parent_sock, Permissions::from_mode(0o600))?;
    fs::set_permissions(&bad_parent, Permissions::from_mode(0o720))?;
    let bp_client = UnixSpeakBridgeClient::new(vec![bad_parent_sock]);
    assert!(matches!(
        bp_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let stale_sock = dir.path().join("stale.sock");
    {
        let _stale_listener = UnixListener::bind(&stale_sock)?;
        fs::set_permissions(&stale_sock, Permissions::from_mode(0o600))?;
    }
    let stale_client = UnixSpeakBridgeClient::new(vec![stale_sock]);
    assert!(matches!(
        stale_client.fetch_status(),
        Err(SpeakBridgeError::Unavailable(_))
    ));

    let live_sock = dir.path().join("live.sock");
    let listener = UnixListener::bind(&live_sock)?;
    fs::set_permissions(&live_sock, Permissions::from_mode(0o600))?;

    let server_thread = thread::spawn(move || {
        for expected in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = Vec::new();
            let _ = stream.read_to_end(&mut req_buf);
            let req_text = String::from_utf8_lossy(&req_buf);
            let response: Vec<u8> = if expected == 3 {
                vec![b'x'; MAX_SPEAK_RESPONSE_BYTES + 64]
            } else if req_text.contains("\"status\"") {
                br#"{"ok":true,"data":{"version":"0.1.0","protocol_version":1,"standalone":true,"transcript_count":2,"encrypted":true}}
"#.to_vec()
            } else if req_text.contains("\"list_transcripts\"") {
                br#"{"ok":true,"data":{"total":2,"offset":0,"limit":50,"transcripts":[{"id":"mtg-01","mode":"meeting","created_at_unix_ms":1000,"updated_at_unix_ms":2000,"title":"Standup","app_bundle_id":"us.zoom.xos","app_name":"Zoom","segment_count":2,"duration_ms":3500}]}}
"#.to_vec()
            } else if req_text.contains("\"get_transcript\"") {
                br#"{"ok":true,"data":{"record":{"record_id":"mtg-01","mode":"meeting","created_at_unix_ms":1000,"host_time_ns":1000,"segments":[{"speaker":"me","start_ms":500,"end_ms":1500,"host_time_ns":500,"text":"Ship MUX-07."},{"speaker":"others","start_ms":2000,"end_ms":3500,"host_time_ns":2000,"text":"Sounds good."}]},"updated_at_unix_ms":2000,"title":"Standup","app_context":null,"clean_text":"Ship MUX-07. Sounds good.","markdown":"[00:00.5] Me: Ship MUX-07.\n[00:02.0] Others: Sounds good.\n"}}
"#.to_vec()
            } else {
                br#"{"ok":false,"error":{"code":"unknown","message":"bad op"}}
"#
                .to_vec()
            };
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });

    let client = UnixSpeakBridgeClient::new(vec![live_sock]);
    let status = client.fetch_status()?;
    assert_eq!(
        status,
        SpeakStatus {
            version: "0.1.0".into(),
            protocol_version: 1,
            standalone: true,
            transcript_count: 2,
            encrypted: true,
        }
    );

    let list = client.list_transcripts(0, 50)?;
    assert_eq!(list.total, 2);
    assert_eq!(list.transcripts.len(), 1);
    assert_eq!(list.transcripts[0].id, "mtg-01");
    assert_eq!(list.transcripts[0].mode, SpeakTranscriptMode::Meeting);
    assert_eq!(list.transcripts[0].title.as_deref(), Some("Standup"));

    let detail = client.get_transcript("mtg-01")?;
    assert_eq!(detail.id, "mtg-01");
    assert_eq!(detail.segments.len(), 2);
    assert_eq!(detail.segments[0].speaker, SpeakSpeaker::Me);
    assert_eq!(detail.segments[1].speaker, SpeakSpeaker::Others);
    assert!(detail.markdown.contains("Ship MUX-07."));
    let debug_repr = format!("{detail:?}");
    assert!(!debug_repr.contains("Ship MUX-07."));
    assert!(!debug_repr.contains("Standup"));
    assert!(debug_repr.contains("[REDACTED]"));

    let oversized = client.fetch_status();
    assert!(matches!(oversized, Err(SpeakBridgeError::ResponseTooLarge)));

    let _ = server_thread.join();
    Ok(())
}

#[test]
fn sim_speak_bridge_supports_deterministic_offline_queries() -> TestResult {
    let summary = SpeakTranscriptSummary {
        id: "rec-sim-1".into(),
        mode: SpeakTranscriptMode::Meeting,
        created_at_unix_ms: 1000,
        updated_at_unix_ms: 2000,
        title: Some("Design Review".into()),
        app_name: Some("Meet".into()),
        segment_count: 1,
        duration_ms: 1200,
    };
    let detail = SpeakTranscriptDetail {
        id: "rec-sim-1".into(),
        mode: SpeakTranscriptMode::Meeting,
        title: Some("Design Review".into()),
        updated_at_unix_ms: 2000,
        segments: vec![SpeakTranscriptSegment {
            speaker: SpeakSpeaker::Me,
            start_ms: 0,
            end_ms: 1200,
            text: "Zero network core.".into(),
        }],
        clean_text: "Zero network core.".into(),
        markdown: "[00:00.0] Me: Zero network core.\n".into(),
    };
    let sim = SimSpeakBridge::with_transcripts(vec![(summary, detail)]);
    assert_eq!(sim.fetch_status()?.transcript_count, 1);
    assert_eq!(sim.list_transcripts(0, 10)?.transcripts[0].id, "rec-sim-1");
    assert_eq!(
        sim.get_transcript("rec-sim-1")?.clean_text,
        "Zero network core."
    );
    Ok(())
}

#[test]
fn owo_home_four_step_resolver_and_hardened_usage_tsv_reader() -> TestResult {
    let dir = ShortSocketDir::new("use")?;
    let fake_home = dir.path().join("home");
    fs::create_dir_all(&fake_home)?;

    assert_eq!(
        resolve_owo_home_from_env(None, &fake_home),
        fake_home.join(".owo")
    );

    let legacy_context = fake_home.join("context");
    fs::create_dir_all(legacy_context.join("cache"))?;
    assert_eq!(resolve_owo_home_from_env(None, &fake_home), legacy_context);

    let canonical_owo = fake_home.join(".owo");
    fs::create_dir_all(canonical_owo.join("cache"))?;
    assert_eq!(resolve_owo_home_from_env(None, &fake_home), canonical_owo);

    let explicit_owo = dir.path().join("custom-owo");
    assert_eq!(
        resolve_owo_home_from_env(Some(&format!("{}/", explicit_owo.display())), &fake_home),
        explicit_owo
    );
    assert_eq!(
        resolve_owo_home_from_env(Some("../relative"), &fake_home),
        canonical_owo
    );

    let explicit_file = dir.path().join("explicit-usage.txt");
    assert_eq!(
        usage_cache_candidate_paths_with_env(None, &fake_home, Some(&explicit_file)),
        vec![explicit_file]
    );

    let candidates = usage_cache_candidate_paths_with_env(
        Some(explicit_owo.to_str().unwrap_or("")),
        &fake_home,
        None,
    );
    assert_eq!(candidates[0], explicit_owo.join("cache/usage.txt"));
    assert_eq!(candidates[1], fake_home.join(".owo/cache/usage.txt"));
    assert_eq!(candidates[2], fake_home.join("context/cache/usage.txt"));

    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Missing
    );

    let owo_usage = canonical_owo.join("cache/usage.txt");
    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, "1000\t12\t3h\t10\t5d\t4\n")?;
    symlink(&decoy, &owo_usage)?;
    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Unreadable
    );
    fs::remove_file(&owo_usage)?;

    let oversized = "1".repeat(MAX_USAGE_CACHE_FILE_BYTES + 32);
    fs::write(&owo_usage, oversized)?;
    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Unreadable
    );

    fs::write(&owo_usage, "5000\t32\t3h36m\x1b[31m\t5\t6d8h\x07\t4\n")?;
    let loaded = load_usage_cache_from_env(None, &fake_home, None);
    let UsageCacheState::Available(metrics) = loaded else {
        return Err(format!("expected Available usage metrics, got {loaded:?}").into());
    };
    assert_eq!(metrics.five_hour_reset, "3h36m[31m");
    assert_eq!(metrics.seven_day_reset, "6d8h");
    assert_eq!(metrics.pace_percent, 4);

    let sanitized =
        parse_usage_tsv("5000\t32\t3h\x00m\t5\t6d\x1bh\t-8\n").ok_or("expected sanitized parse")?;
    assert!(!sanitized.five_hour_reset.chars().any(char::is_control));
    assert!(!sanitized.seven_day_reset.chars().any(char::is_control));

    assert_eq!(pace_state_token_hex(4, false), OWO_TOKEN_HAPPY_HEX);
    assert_eq!(pace_state_token_hex(-8, false), OWO_TOKEN_WORKING_HEX);
    assert_eq!(pace_state_token_hex(-18, false), OWO_TOKEN_ALERT_HEX);
    assert_eq!(pace_state_token_hex(4, true), OWO_TOKEN_IDLE_HEX);
    Ok(())
}
