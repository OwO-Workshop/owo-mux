use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use owo_mux_core::{
    AgentUsageMetrics, AppSettings, CapabilityTier, ControlCommand, ControlError, ControlServer,
    CoreError, CpuCoreTicks, CpuTicksSample, HostId, JsonValue, LoadLevel, MemoryMetrics, PaceMood,
    ProcessMemoryEntry, SettingsPersistenceError, SimControlServer, StorageVolume,
    UiNavigationTarget, UsageCacheState, build_remote_metrics_collection_script,
    classify_load_level, classify_pace_mood, compute_cpu_metrics, format_bytes,
    format_duration_compact, load_usage_cache_from_home, parse_app_settings,
    parse_collected_metrics_output, parse_cpu_ticks, parse_df_storage, parse_linux_meminfo,
    parse_macos_memory, parse_macos_swap_usage, parse_ps_memory_by_process, parse_top_cpu_usage,
    parse_usage_toml_section, parse_usage_tsv, serialize_app_settings,
    usage_cache_candidate_paths, usage_percent, usage_toml_section_for_provider,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn formats_bytes_durations_percentages_and_bars() {
    assert_eq!(format_bytes(0), "0B");
    assert_eq!(format_bytes(512), "512B");
    assert_eq!(format_bytes(1023), "1023B");
    assert_eq!(format_bytes(1024), "1.0K");
    assert_eq!(format_bytes(2048), "2.0K");
    assert_eq!(format_bytes(1_572_864), "1.5M");
    assert_eq!(format_bytes(17_179_869_184), "16.0G");
    assert_eq!(format_bytes(2_199_023_255_552), "2.0T");

    assert_eq!(format_duration_compact(0), "0s");
    assert_eq!(format_duration_compact(9), "9s");
    assert_eq!(format_duration_compact(59), "59s");
    assert_eq!(format_duration_compact(60), "1m");
    assert_eq!(format_duration_compact(600), "10m");
    assert_eq!(format_duration_compact(3600), "1h00m");
    assert_eq!(format_duration_compact(4980), "1h23m");
    assert_eq!(format_duration_compact(180_000), "2d2h");

    assert_eq!(usage_percent(0, 0), 0.0);
    assert_eq!(usage_percent(1, 4), 25.0);
    assert_eq!(usage_percent(500, 400), 100.0);
}

#[test]
fn classifies_load_levels_and_pace_moods_on_both_sides_of_boundaries() {
    assert_eq!(classify_load_level(-1.0), LoadLevel::Normal);
    assert_eq!(classify_load_level(f32::NAN), LoadLevel::Normal);
    assert_eq!(classify_load_level(59.9), LoadLevel::Normal);
    assert_eq!(classify_load_level(60.0), LoadLevel::Elevated);
    assert_eq!(classify_load_level(84.9), LoadLevel::Elevated);
    assert_eq!(classify_load_level(85.0), LoadLevel::Critical);
    assert_eq!(classify_load_level(100.0), LoadLevel::Critical);

    assert_eq!(classify_pace_mood(10), PaceMood::Coasting);
    assert_eq!(classify_pace_mood(5), PaceMood::Coasting);
    assert_eq!(classify_pace_mood(4), PaceMood::OnPace);
    assert_eq!(classify_pace_mood(0), PaceMood::OnPace);
    assert_eq!(classify_pace_mood(-4), PaceMood::OnPace);
    assert_eq!(classify_pace_mood(-5), PaceMood::BurningFast);
    assert_eq!(classify_pace_mood(-14), PaceMood::BurningFast);
    assert_eq!(classify_pace_mood(-15), PaceMood::TorchingIt);
    assert_eq!(classify_pace_mood(-40), PaceMood::TorchingIt);

    assert_eq!(PaceMood::Coasting.label(), "😴 coasting");
    assert_eq!(PaceMood::OnPace.label(), "👌 on pace");
    assert_eq!(PaceMood::BurningFast.label(), "🔥 burning fast");
    assert_eq!(PaceMood::TorchingIt.label(), "🔥🔥 torching it");
    assert_eq!(PaceMood::Coasting.load_level(), LoadLevel::Normal);
    assert_eq!(PaceMood::OnPace.load_level(), LoadLevel::Normal);
    assert_eq!(PaceMood::BurningFast.load_level(), LoadLevel::Elevated);
    assert_eq!(PaceMood::TorchingIt.load_level(), LoadLevel::Critical);
}

#[test]
fn parses_usage_tsv_fresh_stale_malformed_and_candidate_fallback() -> TestResult {
    let parsed = parse_usage_tsv("1000\t27\t1h31m\t18\t6d5h\t-7\n").ok_or("expected valid TSV")?;
    assert_eq!(
        parsed,
        AgentUsageMetrics {
            epoch_secs: 1000,
            five_hour_percent: 27.0,
            five_hour_reset: "1h31m".into(),
            seven_day_percent: 18.0,
            seven_day_reset: "6d5h".into(),
            pace_percent: -7,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        }
    );
    assert!(!parsed.is_stale(1300));
    assert!(parsed.is_stale(1301));
    assert_eq!(parsed.pace_mood(), PaceMood::BurningFast);

    assert!(parse_usage_tsv("1000\t27\t1h31m\n").is_none());
    assert!(parse_usage_tsv("1000\t\t\t\t\t\n").is_none());
    assert!(parse_usage_tsv("1000\tNaN\t1h\t10\t2d\t0\n").is_none());
    assert!(parse_usage_tsv("").is_none());

    let paths = usage_cache_candidate_paths(Path::new("/Users/tester"));
    assert_eq!(paths[0], Path::new("/Users/tester/context/cache/usage.txt"));
    assert_eq!(
        paths[1],
        Path::new("/Users/tester/.claude/statusline/usage.txt")
    );

    let tmp_dir =
        std::env::temp_dir().join(format!("owo-mux-usage-cache-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;

    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Missing
    );

    let fallback = tmp_dir.join(".claude/statusline/usage.txt");
    if let Some(parent) = fallback.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&fallback, "2000\t42\t2h10m\t15\t5d4h\t6\n")?;
    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Available(AgentUsageMetrics {
            epoch_secs: 2000,
            five_hour_percent: 42.0,
            five_hour_reset: "2h10m".into(),
            seven_day_percent: 15.0,
            seven_day_reset: "5d4h".into(),
            pace_percent: 6,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        })
    );

    let primary = tmp_dir.join("context/cache/usage.txt");
    if let Some(parent) = primary.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&primary, "3000\t85\t1h53m\t21\t6d20h\t-19\n")?;
    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Available(AgentUsageMetrics {
            epoch_secs: 3000,
            five_hour_percent: 85.0,
            five_hour_reset: "1h53m".into(),
            seven_day_percent: 21.0,
            seven_day_reset: "6d20h".into(),
            pace_percent: -19,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        })
    );

    fs::write(&primary, "corrupt-row\n")?;
    fs::remove_file(&fallback)?;
    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Unreadable
    );

    fs::remove_dir_all(&tmp_dir)?;
    Ok(())
}

#[test]
fn parses_cpu_ticks_deltas_and_top_fallback() -> TestResult {
    let prev = parse_cpu_ticks("cpu0 100 50 850 0\ncpu1 200 100 700 0\n");
    let curr = parse_cpu_ticks("cpu0 150 75 875 0\ncpu1 250 150 700 0\n");
    let metrics = compute_cpu_metrics(&prev, &curr).ok_or("expected CPU delta metrics")?;
    assert_eq!(metrics.per_core_percent.len(), 2);
    assert!((metrics.per_core_percent[0] - 75.0).abs() < 0.01);
    assert!((metrics.per_core_percent[1] - 100.0).abs() < 0.01);
    assert!((metrics.global_percent - 87.5).abs() < 0.01);

    let linux_prev = parse_cpu_ticks("cpu0 100 0 50 850 0 0 0 0\n");
    let linux_curr = parse_cpu_ticks("cpu0 130 10 60 900 0 0 0 0\n");
    let linux_metrics =
        compute_cpu_metrics(&linux_prev, &linux_curr).ok_or("expected Linux CPU delta")?;
    assert_eq!(linux_metrics.per_core_percent.len(), 1);
    assert!((linux_metrics.per_core_percent[0] - 50.0).abs() < 0.01);

    let top_sample =
        "Load Avg: 3.12, 2.80, 2.50\nCPU usage: 62.96% user, 21.91% sys, 15.12% idle\n";
    let top_pct = parse_top_cpu_usage(top_sample).ok_or("expected top CPU usage")?;
    assert!((top_pct - 84.87).abs() < 0.05);
    assert!(parse_top_cpu_usage("unrelated output").is_none());

    let corrupt_ticks = parse_cpu_ticks("cpu0 -5 10 20 30 40\ncpu1 10 20 30 40\n");
    assert_eq!(corrupt_ticks.per_core.len(), 1);
    assert_eq!(corrupt_ticks.per_core[0].user, 10);

    let zero_delta = CpuTicksSample {
        per_core: vec![CpuCoreTicks {
            user: 10,
            system: 5,
            idle: 85,
            nice: 0,
        }],
    };
    let unchanged = compute_cpu_metrics(&zero_delta, &zero_delta).ok_or("expected zero delta")?;
    assert_eq!(unchanged.global_percent, 0.0);
    Ok(())
}

#[test]
fn parses_macos_memory_swap_ps_df_and_linux_meminfo() -> TestResult {
    let swap =
        parse_macos_swap_usage("total = 9216.00M  used = 7712.19M  free = 1503.81M  (encrypted)\n")
            .ok_or("expected swap usage")?;
    assert_eq!(swap.1, 9216 * 1024 * 1024);
    assert!((swap.0 as f64 - 7712.19 * 1024.0 * 1024.0).abs() < 2048.0);

    let vm_stat = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                     6837.
Pages active:                                 338458.
Pages wired down:                             182642.
Pages purgeable:                                1115.
Anonymous pages:                              518449.
Pages occupied by compressor:                 148498.
";
    let mem = parse_macos_memory(
        "17179869184\n",
        vm_stat,
        "total = 2048.00M  used = 512.00M  free = 1536.00M\n",
    )
    .ok_or("expected macOS memory")?;
    assert_eq!(mem.ram_total_bytes, 17_179_869_184);
    let expected_used = (518_449u64 - 1115 + 182_642 + 148_498) * 16_384;
    assert_eq!(mem.ram_used_bytes, expected_used);
    assert_eq!(mem.swap_total_bytes, 2048 * 1024 * 1024);
    assert_eq!(mem.swap_used_bytes, 512 * 1024 * 1024);

    let linux_mem = parse_linux_meminfo(
        "\
MemTotal:       16384000 kB
MemFree:         2000000 kB
MemAvailable:    6384000 kB
SwapTotal:       4096000 kB
SwapFree:        3096000 kB
",
    )
    .ok_or("expected Linux meminfo")?;
    assert_eq!(
        linux_mem,
        MemoryMetrics {
            ram_used_bytes: 10_000_000 * 1024,
            ram_total_bytes: 16_384_000 * 1024,
            swap_used_bytes: 1_000_000 * 1024,
            swap_total_bytes: 4_096_000 * 1024,
        }
    );

    let ps_raw = "\
 102400 /Applications/Browser.app/Contents/MacOS/Browser Helper
 204800 /Applications/Browser.app/Contents/MacOS/Browser Helper
  51200 /usr/bin/cargo
  12288 /sbin/launchd
";
    let top_procs = parse_ps_memory_by_process(ps_raw, 2);
    assert_eq!(
        top_procs,
        vec![
            ProcessMemoryEntry {
                name: "Browser Helper".into(),
                rss_bytes: 307_200 * 1024,
            },
            ProcessMemoryEntry {
                name: "cargo".into(),
                rss_bytes: 51_200 * 1024,
            },
        ]
    );

    let df_raw = "\
Filesystem     1024-blocks      Used  Available Capacity  Mounted on
/dev/disk3s1s1   239362496  16226068   44576632    27%    /
devfs                  251       251          0   100%    /dev
/dev/disk3s6     239362496   9437304   44576632    18%    /System/Volumes/VM
/dev/disk3s5     239362496 149641052   44576632    78%    /System/Volumes/Data
/dev/disk7s1    1953309744 790938848 1162078084    41%    /Volumes/Data Disk
";
    let volumes = parse_df_storage(df_raw);
    assert_eq!(
        volumes,
        vec![
            StorageVolume {
                mount_point: "/".into(),
                used_bytes: (239_362_496 - 44_576_632) * 1024,
                total_bytes: 239_362_496 * 1024,
            },
            StorageVolume {
                mount_point: "/System/Volumes/Data".into(),
                used_bytes: (239_362_496 - 44_576_632) * 1024,
                total_bytes: 239_362_496 * 1024,
            },
            StorageVolume {
                mount_point: "/Volumes/Data Disk".into(),
                used_bytes: (1_953_309_744 - 1_162_078_084) * 1024,
                total_bytes: 1_953_309_744 * 1024,
            },
        ]
    );
    Ok(())
}

#[test]
fn parses_delimited_remote_collector_output_for_macos_host() -> TestResult {
    let script = build_remote_metrics_collection_script(true);
    assert!(script.contains("===CPU_TICKS_1==="));
    assert!(script.contains("===CPU_TICKS_2==="));
    assert!(script.contains("context/cache/usage.txt"));
    assert!(script.contains(".claude/statusline/usage.txt"));

    let payload = "\
===EPOCH===
1700000100
===OS===
Darwin
===CPU_TICKS_1===
cpu0 100 50 850 0
cpu1 200 100 700 0
===CPU_TICKS_2===
cpu0 140 60 900 0
cpu1 240 160 700 0
===TOP_CPU===
===MEMSIZE===
8589934592
===SWAPUSAGE===
total = 1024.00M  used = 256.00M  free = 768.00M
===VM_STAT===
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages wired down: 65536.
Pages purgeable: 0.
Anonymous pages: 131072.
Pages occupied by compressor: 65536.
===PS===
 262144 /usr/local/bin/worker-daemon
 131072 /usr/bin/rust-analyzer
===DF===
Filesystem 1024-blocks Used Available Capacity Mounted on
/dev/disk1s1 100000000 40000000 60000000 40% /
===USAGE===
1700000050\t35\t3h10m\t12\t5d2h\t2
";

    let snapshot =
        parse_collected_metrics_output(HostId::new("devbox"), payload, None, 1700000000)?;
    assert_eq!(snapshot.host_id, HostId::new("devbox"));
    assert_eq!(snapshot.collected_at_epoch_secs, 1700000100);
    assert_eq!(snapshot.cpu.per_core_percent.len(), 2);
    assert!((snapshot.cpu.per_core_percent[0] - 50.0).abs() < 0.01);
    assert!((snapshot.cpu.per_core_percent[1] - 100.0).abs() < 0.01);
    assert!((snapshot.cpu.global_percent - 75.0).abs() < 0.01);
    assert_eq!(snapshot.memory.ram_total_bytes, 8_589_934_592);
    assert_eq!(snapshot.memory.ram_used_bytes, 262_144 * 16_384);
    assert_eq!(snapshot.memory.swap_total_bytes, 1024 * 1024 * 1024);
    assert_eq!(snapshot.memory.swap_used_bytes, 256 * 1024 * 1024);
    assert_eq!(snapshot.top_processes.len(), 2);
    assert_eq!(snapshot.top_processes[0].name, "worker-daemon");
    assert_eq!(snapshot.storage.len(), 1);
    assert_eq!(snapshot.storage[0].mount_point, "/");
    assert!(matches!(
        snapshot.agent_usage,
        UsageCacheState::Available(AgentUsageMetrics {
            pace_percent: 2,
            ..
        })
    ));
    assert!(matches!(
        parse_collected_metrics_output(HostId::new("devbox"), "===EPOCH===\n1700000100\n", None, 0),
        Err(CoreError::BackendFailure { .. })
    ));

    let empty_usage_payload = "===MEMSIZE===\n1024\n===VM_STAT===\n===USAGE===\n";
    let empty_usage_snap =
        parse_collected_metrics_output(HostId::new("devbox"), empty_usage_payload, None, 0)?;
    assert_eq!(empty_usage_snap.agent_usage, UsageCacheState::Unreadable);
    Ok(())
}

#[test]
fn settings_keep_alive_enabled_defaults_true_round_trips_and_validates() -> TestResult {
    assert!(AppSettings::default().keep_alive_enabled);

    let legacy_without_field = r#"{"version": 1}"#;
    assert!(parse_app_settings(legacy_without_field)?.keep_alive_enabled);

    let explicit_null = r#"{"version": 1, "keep_alive_enabled": null}"#;
    assert!(parse_app_settings(explicit_null)?.keep_alive_enabled);

    let disabled = AppSettings {
        keep_alive_enabled: false,
        ..AppSettings::default()
    };
    let serialized_off = serialize_app_settings(&disabled);
    assert!(serialized_off.contains("\"keep_alive_enabled\":false"));
    assert_eq!(parse_app_settings(&serialized_off)?, disabled);

    let enabled = AppSettings {
        keep_alive_enabled: true,
        ..AppSettings::default()
    };
    let serialized_on = serialize_app_settings(&enabled);
    assert!(serialized_on.contains("\"keep_alive_enabled\":true"));
    assert_eq!(parse_app_settings(&serialized_on)?, enabled);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "keep_alive_enabled": "false"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "keep_alive_enabled": 1}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    Ok(())
}

#[test]
fn mcp_settings_keep_alive_and_navigate_system_monitor_round_trip() -> TestResult {
    let mut server = SimControlServer::new_with_local_session()?;

    let initial_settings = server.execute(ControlCommand::GetSettings)?;
    assert_eq!(
        initial_settings
            .as_object()
            .and_then(|obj| obj.get("keep_alive_enabled"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut disable_args = BTreeMap::new();
    disable_args.insert("keep_alive_enabled".into(), JsonValue::Bool(false));
    let disable_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(disable_args))?;
    assert_eq!(disable_cmd.tier(), CapabilityTier::Customize);
    let updated = server.execute(disable_cmd)?;
    assert_eq!(
        updated
            .as_object()
            .and_then(|obj| obj.get("keep_alive_enabled"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let ka_status = server.execute(ControlCommand::GetKeepAliveStatus)?;
    assert_eq!(
        ka_status
            .as_object()
            .and_then(|obj| obj.get("enabled"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut enable_args = BTreeMap::new();
    enable_args.insert("keep_alive_enabled".into(), JsonValue::Bool(true));
    let enable_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(enable_args))?;
    assert_eq!(enable_cmd.tier(), CapabilityTier::Customize);
    let reenabled = server.execute(enable_cmd)?;
    assert_eq!(
        reenabled
            .as_object()
            .and_then(|obj| obj.get("keep_alive_enabled"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut open_args = BTreeMap::new();
    open_args.insert("target".into(), JsonValue::String("system_monitor".into()));
    open_args.insert("action".into(), JsonValue::String("open".into()));
    let open_cmd = ControlCommand::from_tool_call("navigate_ui", &JsonValue::Object(open_args))?;
    assert_eq!(
        open_cmd,
        ControlCommand::NavigateUi {
            target: UiNavigationTarget::SystemMonitor { open: true }
        }
    );
    assert_eq!(open_cmd.tier(), CapabilityTier::Customize);
    let open_resp = server.execute(open_cmd)?;
    assert_eq!(
        open_resp
            .as_object()
            .and_then(|obj| obj.get("ui"))
            .and_then(JsonValue::as_object)
            .and_then(|ui| ui.get("system_monitor_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let state_open = server.execute(ControlCommand::GetState)?;
    assert!(
        state_open
            .get("sessions")
            .and_then(JsonValue::as_array)
            .is_some_and(|sessions| sessions.iter().any(|s| {
                s.get("title").and_then(JsonValue::as_str) == Some("System Monitor")
            }))
    );

    let close_resp = server.execute(ControlCommand::NavigateUi {
        target: UiNavigationTarget::SystemMonitor { open: false },
    })?;
    assert_eq!(
        close_resp
            .as_object()
            .and_then(|obj| obj.get("ui"))
            .and_then(JsonValue::as_object)
            .and_then(|ui| ui.get("system_monitor_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let state_closed = server.execute(ControlCommand::GetState)?;
    assert!(
        !state_closed
            .get("sessions")
            .and_then(JsonValue::as_array)
            .is_some_and(|sessions| sessions.iter().any(|s| {
                s.get("title").and_then(JsonValue::as_str) == Some("System Monitor")
            }))
    );

    server
        .power_sim()
        .fail_next_release("iokit release denied")?;
    let mut failing_args = BTreeMap::new();
    failing_args.insert("keep_alive_enabled".into(), JsonValue::Bool(false));
    failing_args.insert("confirm_close_session".into(), JsonValue::Bool(false));
    let failing_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(failing_args))?;
    assert!(matches!(
        server.execute(failing_cmd),
        Err(ControlError::Core(CoreError::BackendFailure { .. }))
    ));
    let after_failure = server.execute(ControlCommand::GetSettings)?;
    let obj = after_failure
        .as_object()
        .ok_or("expected settings object")?;
    assert_eq!(
        obj.get("keep_alive_enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        obj.get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    Ok(())
}

#[test]
fn status_bar_color_scales_projection_stale_missing_and_remote_usage_script() -> TestResult {
    use owo_mux_core::{
        CpuMetrics, STATUS_BAR_USAGE_REFRESH_INTERVAL_MS, SessionTelemetry, StatusBarInput,
        StatusBarSegmentKind, StatusBarSettings, StatusBarTone, SystemMetricsSnapshot,
        build_remote_usage_cache_script, classify_status_bar_context_tone,
        classify_status_bar_pace_tone, classify_status_bar_plan_tone, format_status_bar_pace,
        normalize_plan_percent, parse_collected_usage_output, project_status_bar,
    };

    assert_eq!(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS, 10_000);

    assert_eq!(classify_status_bar_context_tone(0), StatusBarTone::Green);
    assert_eq!(classify_status_bar_context_tone(59), StatusBarTone::Green);
    assert_eq!(classify_status_bar_context_tone(60), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_context_tone(79), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_context_tone(80), StatusBarTone::Red);
    assert_eq!(classify_status_bar_context_tone(100), StatusBarTone::Red);

    assert_eq!(normalize_plan_percent(-1.0), 0);
    assert_eq!(normalize_plan_percent(-0.1), 0);
    assert_eq!(normalize_plan_percent(f32::NAN), 0);
    assert_eq!(normalize_plan_percent(f32::INFINITY), 0);
    assert_eq!(normalize_plan_percent(49.4), 49);
    assert_eq!(normalize_plan_percent(49.6), 50);
    assert_eq!(normalize_plan_percent(79.4), 79);
    assert_eq!(normalize_plan_percent(79.6), 80);
    assert_eq!(normalize_plan_percent(150.0), 100);

    assert_eq!(classify_status_bar_plan_tone(-1.0), StatusBarTone::Green);
    assert_eq!(classify_status_bar_plan_tone(-0.1), StatusBarTone::Green);
    assert_eq!(
        classify_status_bar_plan_tone(f32::NAN),
        StatusBarTone::Green
    );
    assert_eq!(classify_status_bar_plan_tone(49.4), StatusBarTone::Green);
    assert_eq!(classify_status_bar_plan_tone(49.6), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_plan_tone(50.0), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_plan_tone(79.4), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_plan_tone(79.6), StatusBarTone::Red);
    assert_eq!(classify_status_bar_plan_tone(80.0), StatusBarTone::Red);
    assert_eq!(classify_status_bar_plan_tone(150.0), StatusBarTone::Red);

    let sanitized_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 49.6,
        five_hour_reset: String::new(),
        seven_day_percent: f32::NAN,
        seven_day_reset: String::new(),
        pace_percent: 0,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let sanitized_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_subagents: false,
            show_system_summary: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &sanitized_usage,
        now_epoch_secs: 1_000,
        keep_alive_enabled: false,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected sanitized usage view")?;
    assert_eq!(sanitized_view.plain_text(), "5h 50% · 7d 0% · pace ±0%");
    assert_eq!(sanitized_view.segments[0].tone, StatusBarTone::Yellow);
    assert_eq!(sanitized_view.segments[1].tone, StatusBarTone::Green);

    assert_eq!(classify_status_bar_pace_tone(4), StatusBarTone::Green);
    assert_eq!(classify_status_bar_pace_tone(0), StatusBarTone::Green);
    assert_eq!(classify_status_bar_pace_tone(-4), StatusBarTone::Green);
    assert_eq!(classify_status_bar_pace_tone(-5), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_pace_tone(-14), StatusBarTone::Yellow);
    assert_eq!(classify_status_bar_pace_tone(-15), StatusBarTone::Red);
    assert_eq!(classify_status_bar_pace_tone(-30), StatusBarTone::Red);

    assert_eq!(format_status_bar_pace(4), "+4%");
    assert_eq!(format_status_bar_pace(0), "±0%");
    assert_eq!(format_status_bar_pace(-12), "-12%");

    let fresh_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 32.0,
        five_hour_reset: "3h36m".into(),
        seven_day_percent: 5.0,
        seven_day_reset: "6d8h".into(),
        pace_percent: 4,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let populated_snapshot = SystemMetricsSnapshot {
        host_id: HostId::new("devbox"),
        collected_at_epoch_secs: 1_300,
        cpu: CpuMetrics {
            global_percent: 34.2,
            per_core_percent: vec![34.2],
        },
        memory: MemoryMetrics {
            ram_used_bytes: 14,
            ram_total_bytes: 32,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
        },
        top_processes: Vec::new(),
        storage: vec![
            StorageVolume {
                mount_point: "/Volumes/Extra".into(),
                used_bytes: 90,
                total_bytes: 100,
            },
            StorageVolume {
                mount_point: "/".into(),
                used_bytes: 128,
                total_bytes: 256,
            },
        ],
        agent_usage: fresh_usage.clone(),
        raw_cpu_ticks: None,
    };
    let full_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry {
            context_used_percent: Some(27),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        },
        usage: &fresh_usage,
        now_epoch_secs: 1_300,
        keep_alive_enabled: true,
        active_host_label: Some("Dev Box"),
        system_metrics: Some(&populated_snapshot),
    })
    .ok_or("expected visible status bar view")?;
    assert_eq!(
        full_view.plain_text(),
        "ctx 27% · ⚡ 2 · 5h 32% (3h) · 7d 5% (6d) · pace +4% · Dev Box · CPU 34% · RAM 44% · Disk 50%"
    );
    assert!(!full_view.plain_text().contains('\u{2615}'));
    assert_eq!(full_view.segments.len(), 5);
    assert_eq!(
        full_view.segments[0].kind,
        StatusBarSegmentKind::ContextWindow
    );
    assert_eq!(full_view.segments[0].tone, StatusBarTone::Green);
    assert_eq!(full_view.segments[1].kind, StatusBarSegmentKind::Subagents);
    assert_eq!(full_view.segments[1].value, "⚡ 2");
    assert_eq!(
        full_view.segments[2].kind,
        StatusBarSegmentKind::FiveHourQuota
    );
    assert_eq!(full_view.segments[2].tone, StatusBarTone::Green);
    assert_eq!(
        full_view.segments[3].kind,
        StatusBarSegmentKind::SevenDayQuota
    );
    assert_eq!(full_view.segments[3].tone, StatusBarTone::Green);
    assert_eq!(full_view.segments[4].kind, StatusBarSegmentKind::Pace);
    assert_eq!(full_view.segments[4].tone, StatusBarTone::Green);
    let pill = full_view
        .system_pill
        .as_ref()
        .ok_or("expected clickable system stats")?;
    assert_eq!(pill.host_label.as_deref(), Some("Dev Box"));
    assert_eq!(pill.label, "Dev Box · CPU 34% · RAM 44% · Disk 50%");
    assert_eq!(pill.tone, StatusBarTone::Green);
    assert_eq!(pill.metrics.len(), 3);
    assert_eq!(pill.metrics[0].kind, StatusBarSegmentKind::SystemCpu);
    assert_eq!(pill.metrics[0].prefix, "CPU");
    assert_eq!(pill.metrics[0].value, "34%");
    assert_eq!(pill.metrics[0].tone, StatusBarTone::Green);
    assert_eq!(pill.metrics[1].kind, StatusBarSegmentKind::SystemRam);
    assert_eq!(pill.metrics[1].prefix, "RAM");
    assert_eq!(pill.metrics[1].value, "44%");
    assert_eq!(pill.metrics[1].tone, StatusBarTone::Green);
    assert_eq!(pill.metrics[2].kind, StatusBarSegmentKind::SystemDisk);
    assert_eq!(pill.metrics[2].prefix, "Disk");
    assert_eq!(pill.metrics[2].value, "50%");
    assert_eq!(pill.metrics[2].tone, StatusBarTone::Green);
    assert_eq!(
        pill.tooltip,
        "Dev Box · Click to open System Monitor (⌘S) · Keep Alive On"
    );

    let threshold_snapshot = SystemMetricsSnapshot {
        host_id: HostId::new("devbox"),
        collected_at_epoch_secs: 1_300,
        cpu: CpuMetrics {
            global_percent: 59.6,
            per_core_percent: vec![59.6],
        },
        memory: MemoryMetrics {
            ram_used_bytes: 85,
            ram_total_bytes: 100,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
        },
        top_processes: Vec::new(),
        storage: vec![StorageVolume {
            mount_point: "/Volumes/Data".into(),
            used_bytes: 59,
            total_bytes: 100,
        }],
        agent_usage: UsageCacheState::Missing,
        raw_cpu_ticks: None,
    };
    let threshold_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 1_300,
        keep_alive_enabled: false,
        active_host_label: Some("Build Box"),
        system_metrics: Some(&threshold_snapshot),
    })
    .ok_or("expected threshold status bar view")?;
    let threshold_pill = threshold_view
        .system_pill
        .as_ref()
        .ok_or("expected threshold system stats")?;
    assert_eq!(threshold_pill.host_label.as_deref(), Some("Build Box"));
    assert_eq!(
        threshold_pill.label,
        "Build Box · CPU 60% · RAM 85% · Disk 59%"
    );
    assert_eq!(threshold_pill.metrics[0].tone, StatusBarTone::Yellow);
    assert_eq!(threshold_pill.metrics[1].tone, StatusBarTone::Red);
    assert_eq!(threshold_pill.metrics[2].tone, StatusBarTone::Green);
    assert_eq!(threshold_pill.tone, StatusBarTone::Red);
    assert_eq!(
        threshold_pill.tooltip,
        "Build Box · Click to open System Monitor (⌘S) · Keep Alive Off"
    );

    let partial_snapshot = SystemMetricsSnapshot {
        host_id: HostId::new("partial"),
        collected_at_epoch_secs: 1_300,
        cpu: CpuMetrics {
            global_percent: f32::NAN,
            per_core_percent: Vec::new(),
        },
        memory: MemoryMetrics {
            ram_used_bytes: 0,
            ram_total_bytes: 0,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
        },
        top_processes: Vec::new(),
        storage: Vec::new(),
        agent_usage: UsageCacheState::Missing,
        raw_cpu_ticks: None,
    };
    let partial_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 1_300,
        keep_alive_enabled: true,
        active_host_label: Some("   "),
        system_metrics: Some(&partial_snapshot),
    })
    .ok_or("expected partial status bar view")?;
    let partial_pill = partial_view
        .system_pill
        .as_ref()
        .ok_or("expected partial system stats")?;
    assert_eq!(partial_pill.host_label, None);
    assert_eq!(partial_pill.label, "CPU -- · RAM -- · Disk --");
    assert_eq!(partial_pill.tone, StatusBarTone::Dim);
    assert_eq!(
        partial_pill.tooltip,
        "Click to open System Monitor (⌘S) · Keep Alive On"
    );

    let stale_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry {
            context_used_percent: Some(82),
            active_subagents: Some(0),
            ..SessionTelemetry::default()
        },
        usage: &fresh_usage,
        now_epoch_secs: 1_301,
        keep_alive_enabled: false,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected stale status bar view")?;
    assert_eq!(stale_view.segments[0].tone, StatusBarTone::Red);
    assert!(
        stale_view
            .segments
            .iter()
            .all(|seg| seg.kind != StatusBarSegmentKind::Subagents)
    );
    let stale_badge = stale_view.segments.last().ok_or("expected stale badge")?;
    assert_eq!(stale_badge.kind, StatusBarSegmentKind::StaleIndicator);
    assert_eq!(stale_badge.value, "(stale)");
    assert_eq!(stale_badge.tone, StatusBarTone::Dim);
    let stale_pill = stale_view
        .system_pill
        .as_ref()
        .ok_or("expected fallback system stats")?;
    assert_eq!(stale_pill.host_label, None);
    assert_eq!(stale_pill.label, "CPU -- · RAM -- · Disk --");
    assert_eq!(stale_pill.tone, StatusBarTone::Dim);
    assert!(
        stale_pill
            .metrics
            .iter()
            .all(|metric| metric.value == "--" && metric.tone == StatusBarTone::Dim)
    );
    assert_eq!(
        stale_pill.tooltip,
        "Click to open System Monitor (⌘S) · Keep Alive Off"
    );

    let missing_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 1_500,
        keep_alive_enabled: true,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected missing-usage status bar view")?;
    assert_eq!(
        missing_view.plain_text(),
        "ctx -- · plan n/a · CPU -- · RAM -- · Disk --"
    );
    assert!(!missing_view.plain_text().contains('\u{2615}'));
    assert_eq!(missing_view.segments[0].tone, StatusBarTone::Dim);
    assert_eq!(
        missing_view.segments[1].kind,
        StatusBarSegmentKind::PlanUnavailable
    );
    assert_eq!(missing_view.segments[1].tone, StatusBarTone::Dim);

    let hidden = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            visible: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry {
            context_used_percent: Some(27),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        },
        usage: &fresh_usage,
        now_epoch_secs: 1_050,
        keep_alive_enabled: true,
        active_host_label: None,
        system_metrics: Some(&populated_snapshot),
    });
    assert!(hidden.is_none());

    let script = build_remote_usage_cache_script();
    assert!(script.contains("===EPOCH==="));
    assert!(script.contains("===USAGE==="));
    assert!(script.contains("context/cache/usage.txt"));
    assert!(script.contains(".claude/statusline/usage.txt"));
    assert!(!script.contains("vm_stat"));
    assert!(!script.contains("ps -axo"));

    let (parsed_state, epoch) = parse_collected_usage_output(
        "===EPOCH===\n2000\n===USAGE===\n1990\t54\t2h15m\t81\tnow\t-15\n",
        100,
    );
    assert_eq!(epoch, 2000);
    let UsageCacheState::Available(remote_usage) = parsed_state else {
        return Err("expected Available usage from remote output".into());
    };
    assert_eq!(remote_usage.five_hour_percent, 54.0);
    assert_eq!(remote_usage.seven_day_percent, 81.0);
    assert_eq!(remote_usage.pace_percent, -15);

    let now_reset_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_subagents: false,
            show_system_summary: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Available(remote_usage),
        now_epoch_secs: 2000,
        keep_alive_enabled: false,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected plan-only status bar view")?;
    assert_eq!(
        now_reset_view.plain_text(),
        "5h 54% (2h) · 7d 81% · pace -15%"
    );
    let short_unit_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 2_000,
        five_hour_percent: 18.0,
        five_hour_reset: "45m".into(),
        seven_day_percent: 31.0,
        seven_day_reset: "<1m".into(),
        pace_percent: 4,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let short_unit_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_subagents: false,
            show_system_summary: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &short_unit_usage,
        now_epoch_secs: 2_000,
        keep_alive_enabled: false,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected short-unit status bar view")?;
    assert_eq!(
        short_unit_view.plain_text(),
        "5h 18% (45m) · 7d 31% (<1m) · pace +4%"
    );
    assert_eq!(now_reset_view.segments[0].tone, StatusBarTone::Yellow);
    assert_eq!(now_reset_view.segments[1].tone, StatusBarTone::Red);
    assert_eq!(now_reset_view.segments[2].tone, StatusBarTone::Red);
    assert!(now_reset_view.system_pill.is_none());

    let (missing_state, fallback_epoch) = parse_collected_usage_output(
        "===EPOCH===\nnot-a-number\n===USAGE===\n__OWO_MUX_USAGE_MISSING__\n",
        777,
    );
    assert_eq!(missing_state, UsageCacheState::Missing);
    assert_eq!(fallback_epoch, 777);

    let (unreadable_state, _) =
        parse_collected_usage_output("===EPOCH===\n2000\n===USAGE===\nbad-row\n", 777);
    assert_eq!(unreadable_state, UsageCacheState::Unreadable);

    Ok(())
}

#[test]
fn parses_agy_usage_json_with_epoch_filtering_countdowns_pace_and_malformed_inputs() -> TestResult {
    use owo_mux_core::{format_reset_countdown, parse_agy_usage_json, parse_rfc3339_utc_epoch};

    assert_eq!(parse_rfc3339_utc_epoch("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339_utc_epoch("2026-12-04T06:50:01Z"),
        Some(1_796_367_001)
    );
    assert_eq!(
        parse_rfc3339_utc_epoch("2026-12-10T15:50:01.425Z"),
        Some(1_796_917_801)
    );
    assert_eq!(
        parse_rfc3339_utc_epoch("2024-02-29T12:00:00Z"),
        Some(1_709_208_000)
    );
    assert_eq!(parse_rfc3339_utc_epoch("2025-02-29T12:00:00Z"), None);
    assert_eq!(parse_rfc3339_utc_epoch("not-a-timestamp"), None);

    let now_epoch = 1_796_353_621;
    assert_eq!(format_reset_countdown(None, now_epoch), "");
    assert_eq!(format_reset_countdown(Some(0), now_epoch), "");
    assert_eq!(format_reset_countdown(Some(86_400), now_epoch), "");
    assert_eq!(format_reset_countdown(Some(now_epoch), now_epoch), "now");
    assert_eq!(
        format_reset_countdown(Some(now_epoch - 5), now_epoch),
        "now"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 59), now_epoch),
        "<1m"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 720), now_epoch),
        "12m"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 10_800), now_epoch),
        "3h"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 13_380), now_epoch),
        "3h43m"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 518_400), now_epoch),
        "6d"
    );
    assert_eq!(
        format_reset_countdown(Some(now_epoch + 564_180), now_epoch),
        "6d12h"
    );

    let live_payload = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Claude and GPT models",
                        "buckets": [
                            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"},
                            {"id": "3p-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}
                        ]
                    },
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.50935477, "reset_time": "2026-12-10T15:50:01Z"},
                            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.67558014, "reset_time": "2026-12-04T06:50:01Z"}
                        ]
                    }
                ]
            }
        }
    }"#;
    let parsed = parse_agy_usage_json(live_payload, now_epoch).ok_or("expected agy usage")?;
    assert_eq!(parsed.epoch_secs, now_epoch);
    assert!((parsed.five_hour_percent - 32.442).abs() < 0.05);
    assert_eq!(parsed.five_hour_reset, "3h43m");
    assert!((parsed.seven_day_percent - 49.065).abs() < 0.05);
    assert_eq!(parsed.seven_day_reset, "6d12h");
    assert_eq!(parsed.pace_percent, -42);

    let all_unused = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"},
                            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}
                        ]
                    }
                ]
            }
        }
    }"#;
    let unused = parse_agy_usage_json(all_unused, now_epoch).ok_or("expected unused fallback")?;
    assert_eq!(unused.five_hour_percent, 0.0);
    assert_eq!(unused.seven_day_percent, 0.0);
    assert_eq!(unused.five_hour_reset, "");
    assert_eq!(unused.seven_day_reset, "");
    assert_eq!(unused.pace_percent, 0);

    let error_status = r#"{"status":"ERROR","command":{"name":"usage","data":{"groups":[]}}}"#;
    assert!(parse_agy_usage_json(error_status, now_epoch).is_none());
    assert!(parse_agy_usage_json("{not json", now_epoch).is_none());
    assert!(parse_agy_usage_json("", now_epoch).is_none());
    Ok(())
}

#[test]
fn parses_agy_transcript_context_with_truncated_head_model_windows_tokens_and_labels() -> TestResult
{
    use owo_mux_core::{
        AgySessionContext, agy_context_window_for_model, format_agy_model_label,
        format_compact_tokens, parse_agy_transcript_context,
    };

    assert_eq!(format_compact_tokens(0), "0");
    assert_eq!(format_compact_tokens(999), "999");
    assert_eq!(format_compact_tokens(1_000), "1k");
    assert_eq!(format_compact_tokens(82_297), "82k");
    assert_eq!(format_compact_tokens(268_400), "268k");
    assert_eq!(format_compact_tokens(999_499), "999k");
    assert_eq!(format_compact_tokens(999_500), "1.0M");
    assert_eq!(format_compact_tokens(1_240_000), "1.2M");

    assert_eq!(
        format_agy_model_label("gemini-4-neon-high").as_deref(),
        Some("Gemini 4 Neon·high")
    );
    assert_eq!(
        format_agy_model_label("claude-opus-5-5-high").as_deref(),
        Some("Claude Opus 5.5·high")
    );
    assert_eq!(
        format_agy_model_label("claude-sonnet-4-5-medium").as_deref(),
        Some("Claude Sonnet 4.5·medium")
    );
    assert_eq!(
        format_agy_model_label("gemini-2.5-pro").as_deref(),
        Some("Gemini 2.5 Pro")
    );
    assert_eq!(format_agy_model_label("   "), None);

    assert_eq!(
        agy_context_window_for_model(Some("gemini-4-neon-high")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("gemini-3-pro")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("gemini-2.5-pro")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-4-7")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-4-7-high")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-4.7")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-5")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-5-5-high")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-sonnet-4-6")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-sonnet-4-7-medium")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-sonnet-5-5")),
        1_000_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-4-5")),
        200_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-sonnet-4-5-medium")),
        200_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-opus-4-0")),
        200_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-3-7-sonnet")),
        200_000
    );
    assert_eq!(
        agy_context_window_for_model(Some("claude-3-5-sonnet")),
        200_000
    );
    assert_eq!(agy_context_window_for_model(None), 1_000_000);

    let truncated_jsonl = "\
partial-truncated-head-bytes\":\"ignored\"}\n\
{\"step_index\":10,\"model\":\"gemini-4-neon-high\",\"input_tokens\":5000,\"cache_read_tokens\":64000}\n\
{\"step_index\":11,\"source\":\"USER\",\"content\":\"next prompt\"}\n\
{\"step_index\":12,\"model\":\"gemini-4-neon-high\",\"input_tokens\":7659,\"cache_read_tokens\":74638,\"output_tokens\":1216}\n\
{\"step_index\":13,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"tool output\"}\n";

    let parsed = parse_agy_transcript_context(truncated_jsonl).ok_or("expected parsed context")?;
    assert_eq!(
        parsed,
        AgySessionContext {
            context_used_percent: 8,
            context_tokens: 82_297,
            formatted_tokens: "82k".into(),
            model_label: Some("Gemini 4 Neon·high".into()),
        }
    );

    let claude_old =
        r#"{"model":"claude-3-5-sonnet","input_tokens":10000,"cache_read_tokens":90000}"#;
    let parsed_old = parse_agy_transcript_context(claude_old).ok_or("expected claude 200k")?;
    assert_eq!(parsed_old.context_used_percent, 50);
    assert_eq!(parsed_old.formatted_tokens, "100k");

    let claude_1m =
        r#"{"model":"claude-opus-5-5-high","input_tokens":50000,"cache_read_tokens":310000}"#;
    let parsed_1m = parse_agy_transcript_context(claude_1m).ok_or("expected claude 1m")?;
    assert_eq!(parsed_1m.context_used_percent, 36);
    assert_eq!(
        parsed_1m.model_label.as_deref(),
        Some("Claude Opus 5.5·high")
    );

    assert!(parse_agy_transcript_context("{\"type\":\"GENERIC\"}\n").is_none());
    assert!(parse_agy_transcript_context("").is_none());
    Ok(())
}

#[test]
fn resolves_agy_conversation_id_and_loads_tail_from_home_with_symlink_matching() -> TestResult {
    use owo_mux_core::{
        AGY_TRANSCRIPT_TAIL_BYTES, load_agy_session_context_from_home,
        resolve_agy_conversation_id_from_map,
    };

    let map_json = r#"{
        "/Users/tester/Documents/Workspace/project-alpha": "11111111-2222-3333-4444-555555555555",
        "/tmp/bad": "../escape"
    }"#;
    let matched = resolve_agy_conversation_id_from_map(
        map_json,
        "/Volumes/Disk/Workspace/project-alpha/",
        Some("/Volumes/Disk/Workspace/project-alpha"),
        |key| {
            if key == "/Users/tester/Documents/Workspace/project-alpha" {
                Some("/Volumes/Disk/Workspace/project-alpha".into())
            } else {
                None
            }
        },
    );
    assert_eq!(
        matched.as_deref(),
        Some("11111111-2222-3333-4444-555555555555")
    );
    assert_eq!(
        resolve_agy_conversation_id_from_map(map_json, "/tmp/bad", None, |_| None),
        None
    );

    let root = std::env::temp_dir().join(format!("owo-mux-agy-ctx-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let real_workspace = root.join("real-disk/project-alpha");
    let alias_parent = root.join("alias-parent");
    let alias_workspace = alias_parent.join("project-alpha");
    let cid = "aaaa1111-bbbb-2222-cccc-3333dddd4444";
    let cache_dir = root.join(".gemini/antigravity-cli/cache");
    let logs_dir = root.join(format!(
        ".gemini/antigravity-cli/brain/{cid}/.system_generated/logs"
    ));
    fs::create_dir_all(&real_workspace)?;
    fs::create_dir_all(&alias_parent)?;
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&logs_dir)?;

    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_workspace, &alias_workspace)?;
    #[cfg(not(unix))]
    fs::create_dir_all(&alias_workspace)?;

    let mut map = BTreeMap::new();
    map.insert(
        alias_workspace.to_string_lossy().into_owned(),
        JsonValue::String(cid.into()),
    );
    fs::write(
        cache_dir.join("last_conversations.json"),
        JsonValue::Object(map).to_json_string(),
    )?;

    let mut big_transcript = String::with_capacity(AGY_TRANSCRIPT_TAIL_BYTES + 4_096);
    let filler_line = "{\"type\":\"GENERIC\",\"content\":\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}\n";
    while big_transcript.len() < AGY_TRANSCRIPT_TAIL_BYTES + 1_024 {
        big_transcript.push_str(filler_line);
    }
    big_transcript.push_str(
        "{\"model\":\"gemini-4-neon-high\",\"input_tokens\":18000,\"cache_read_tokens\":360000}\n",
    );
    fs::write(logs_dir.join("transcript.jsonl"), big_transcript)?;

    let loaded = load_agy_session_context_from_home(&root, &real_workspace.to_string_lossy())
        .ok_or("expected agy context via canonical symlink match")?;
    assert_eq!(loaded.context_used_percent, 38);
    assert_eq!(loaded.context_tokens, 378_000);
    assert_eq!(loaded.formatted_tokens, "378k");
    assert_eq!(loaded.model_label.as_deref(), Some("Gemini 4 Neon·high"));

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn agy_usage_throttle_cache_clear_cooldowns_allows_immediate_reprobe_and_preserves_cache() {
    use owo_mux_core::{AGY_USAGE_POLL_COOLDOWN_SECS, AgyUsageThrottleCache};

    let mut cache = AgyUsageThrottleCache::default();
    let host_a = HostId::new("local");
    let host_b = HostId::new("remote-dev");
    let metrics_a = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 25.0,
        five_hour_reset: "3h30m".into(),
        seven_day_percent: 40.0,
        seven_day_reset: "5d12h".into(),
        pace_percent: 6,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };
    let metrics_b = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 55.0,
        five_hour_reset: "1h15m".into(),
        seven_day_percent: 70.0,
        seven_day_reset: "3d4h".into(),
        pace_percent: -10,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };

    assert!(cache.try_begin_probe(&host_a, 1_000));
    cache.finish_probe(&host_a, true, Some(metrics_a.clone()), 1_000);
    assert!(cache.try_begin_probe(&host_b, 1_000));
    cache.finish_probe(&host_b, true, Some(metrics_b.clone()), 1_000);

    let inside_cooldown = 1_000 + AGY_USAGE_POLL_COOLDOWN_SECS - 1;
    assert!(!cache.try_begin_probe(&host_a, inside_cooldown));
    assert!(!cache.try_begin_probe(&host_b, inside_cooldown));

    cache.clear_host_cooldown(&host_a);
    assert_eq!(cache.cached_metrics(&host_a), Some(&metrics_a));
    assert!(cache.try_begin_probe(&host_a, inside_cooldown));
    assert!(!cache.try_begin_probe(&host_b, inside_cooldown));

    cache.clear_host_cooldown(&host_a);
    assert!(!cache.try_begin_probe(&host_a, inside_cooldown));
    cache.finish_probe(&host_a, true, Some(metrics_a.clone()), inside_cooldown);
    assert!(!cache.try_begin_probe(&host_a, inside_cooldown + 1));

    cache.clear_all_cooldowns();
    assert_eq!(cache.cached_metrics(&host_a), Some(&metrics_a));
    assert_eq!(cache.cached_metrics(&host_b), Some(&metrics_b));
    assert!(cache.try_begin_probe(&host_a, inside_cooldown + 1));
    assert!(cache.try_begin_probe(&host_b, inside_cooldown + 1));
}

#[test]
fn throttles_agy_usage_fallback_per_host_at_60s_boundaries_and_deduplicates_in_flight() -> TestResult
{
    use owo_mux_core::{AGY_USAGE_POLL_COOLDOWN_SECS, AgyUsageThrottleCache};

    assert_eq!(AGY_USAGE_POLL_COOLDOWN_SECS, 60);

    let mut cache = AgyUsageThrottleCache::default();
    let host_a = HostId::new("local");
    let host_b = HostId::new("devbox");

    assert!(cache.try_begin_probe(&host_a, 1_000));
    assert!(!cache.try_begin_probe(&host_a, 1_000));
    assert!(cache.try_begin_probe(&host_b, 1_000));

    let sample_a = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 32.0,
        five_hour_reset: "3h43m".into(),
        seven_day_percent: 49.0,
        seven_day_reset: "6d12h".into(),
        pace_percent: -42,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };
    cache.finish_probe(&host_a, true, Some(sample_a.clone()), 1_000);
    cache.finish_probe(&host_b, false, None, 1_000);

    assert!(!cache.try_begin_probe(&host_a, 1_059));
    assert_eq!(cache.cached_metrics(&host_a), Some(&sample_a));
    assert!(cache.try_begin_probe(&host_b, 1_001));
    cache.cancel_probe(&host_b);

    assert!(cache.try_begin_probe(&host_a, 1_060));
    cache.finish_probe(&host_a, true, None, 1_060);
    assert_eq!(cache.cached_metrics(&host_a), Some(&sample_a));
    assert!(!cache.try_begin_probe(&host_a, 1_119));
    assert!(cache.try_begin_probe(&host_a, 1_120));
    cache.cancel_probe(&host_a);
    Ok(())
}

#[test]
fn builds_and_parses_remote_agy_usage_and_context_probes_with_safe_shell_quoting() -> TestResult {
    use owo_mux_core::{
        build_remote_metrics_collection_script_with_agy,
        build_remote_usage_cache_script_with_options, parse_collected_metrics_output_with_agy,
        parse_collected_usage_and_context_output, shell_single_quote,
    };

    let tricky_cwd = "/Volumes/Data/user's $(touch /pwned) `id` repo";
    let script = build_remote_usage_cache_script_with_options(Some(tricky_cwd), true);
    assert!(script.contains("===EPOCH==="));
    assert!(script.contains("===USAGE==="));
    assert!(script.contains("===AGY_USAGE==="));
    assert!(script.contains("===AGY_CONTEXT==="));
    assert!(script.contains("$HOME/.local/bin/agy"));
    assert!(script.contains("$HOME/.gemini/antigravity-cli/bin/agy"));
    assert!(script.contains("/opt/homebrew/bin/agy"));
    assert!(script.contains("/usr/local/bin/agy"));
    assert!(script.contains(&shell_single_quote(tricky_cwd)));
    assert!(!script.contains("vm_stat"));

    let throttled_script = build_remote_usage_cache_script_with_options(None, false);
    assert!(!throttled_script.contains("===AGY_USAGE==="));
    assert!(!throttled_script.contains("===AGY_CONTEXT==="));

    let metrics_script = build_remote_metrics_collection_script_with_agy(false, true);
    assert!(metrics_script.contains("===AGY_USAGE==="));
    let metrics_script_throttled = build_remote_metrics_collection_script_with_agy(false, false);
    assert!(!metrics_script_throttled.contains("===AGY_USAGE==="));

    let combined_payload = "\
===EPOCH===
1796353621
===USAGE===
__OWO_MUX_USAGE_MISSING__
===AGY_USAGE===
{\"status\":\"SUCCESS\",\"command\":{\"name\":\"usage\",\"data\":{\"groups\":[{\"name\":\"Gemini Models\",\"buckets\":[{\"window\":\"weekly\",\"remaining_fraction\":0.50935477,\"reset_time\":\"2026-12-10T15:50:01Z\"},{\"window\":\"5h\",\"remaining_fraction\":0.67558014,\"reset_time\":\"2026-12-04T06:50:01Z\"}]}]}}}
===AGY_CONTEXT===
{\"model\":\"gemini-4-neon-high\",\"input_tokens\":7659,\"cache_read_tokens\":74638}
";
    let parsed = parse_collected_usage_and_context_output(combined_payload, 100);
    assert_eq!(parsed.epoch_secs, 1_796_353_621);
    assert_eq!(parsed.usage_cache, UsageCacheState::Missing);
    assert!(parsed.agy_usage_attempted);
    let agy_usage = parsed.agy_usage.ok_or("expected parsed remote agy usage")?;
    assert_eq!(agy_usage.five_hour_reset, "3h43m");
    assert_eq!(agy_usage.seven_day_reset, "6d12h");
    assert_eq!(agy_usage.pace_percent, -42);
    let agy_ctx = parsed
        .agy_context
        .ok_or("expected parsed remote agy context")?;
    assert_eq!(agy_ctx.context_used_percent, 8);
    assert_eq!(agy_ctx.formatted_tokens, "82k");
    assert_eq!(agy_ctx.model_label.as_deref(), Some("Gemini 4 Neon·high"));

    let metrics_payload = "\
===EPOCH===
1796353621
===OS===
Darwin
===MEMSIZE===
8589934592
===VM_STAT===
Pages active: 1000.
===USAGE===
__OWO_MUX_USAGE_MISSING__
===AGY_USAGE===
{\"status\":\"SUCCESS\",\"command\":{\"name\":\"usage\",\"data\":{\"groups\":[{\"name\":\"Gemini Models\",\"buckets\":[{\"window\":\"weekly\",\"remaining_fraction\":0.50935477,\"reset_time\":\"2026-12-10T15:50:01Z\"},{\"window\":\"5h\",\"remaining_fraction\":0.67558014,\"reset_time\":\"2026-12-04T06:50:01Z\"}]}]}}}
";
    let metrics_probe =
        parse_collected_metrics_output_with_agy(HostId::new("devbox"), metrics_payload, None, 0)?;
    assert!(metrics_probe.agy_usage_attempted);
    assert!(metrics_probe.agy_usage.is_some());
    assert_eq!(metrics_probe.snapshot.agent_usage, UsageCacheState::Missing);
    Ok(())
}

#[test]
fn projects_status_bar_with_agy_context_tokens_and_model_label_while_preserving_footer_priority()
-> TestResult {
    use owo_mux_core::{
        AgySessionContext, SessionTelemetry, StatusBarInput, StatusBarSegmentKind,
        StatusBarSettings, StatusBarTone, project_status_bar_with_context,
    };

    let fresh_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 32.0,
        five_hour_reset: "3h43m".into(),
        seven_day_percent: 49.0,
        seven_day_reset: "6d12h".into(),
        pace_percent: -42,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let agy_ctx = AgySessionContext {
        context_used_percent: 8,
        context_tokens: 82_297,
        formatted_tokens: "82k".into(),
        model_label: Some("Gemini 4 Neon·high".into()),
    };

    let with_agy = project_status_bar_with_context(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry {
                context_used_percent: Some(8),
                active_subagents: None,
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: true,
            active_host_label: Some("Local"),
            system_metrics: None,
        },
        Some(&agy_ctx),
    )
    .ok_or("expected status bar view with agy context")?;
    assert_eq!(
        with_agy.plain_text(),
        "Gemini 4 Neon·high · ctx 8% 82k · 5h 32% (3h) · 7d 49% (6d) · pace -42% · Local · CPU -- · RAM -- · Disk --"
    );
    assert_eq!(with_agy.segments[0].kind, StatusBarSegmentKind::Model);
    assert_eq!(with_agy.segments[0].tone, StatusBarTone::Neutral);
    assert_eq!(
        with_agy.segments[1].kind,
        StatusBarSegmentKind::ContextWindow
    );
    assert_eq!(with_agy.segments[1].suffix.as_deref(), Some("82k"));

    let fallback_when_telemetry_none = project_status_bar_with_context(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry::default(),
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        Some(&agy_ctx),
    )
    .ok_or("expected fallback view")?;
    assert_eq!(
        fallback_when_telemetry_none.plain_text(),
        "Gemini 4 Neon·high · ctx 8% 82k · 5h 32% (3h) · 7d 49% (6d) · pace -42% · CPU -- · RAM -- · Disk --"
    );

    let mismatched_footer_wins = project_status_bar_with_context(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry {
                context_used_percent: Some(42),
                active_subagents: None,
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: true,
            active_host_label: None,
            system_metrics: None,
        },
        Some(&agy_ctx),
    )
    .ok_or("expected footer priority view")?;
    assert_eq!(mismatched_footer_wins.segments[1].value, "42%");
    assert_eq!(mismatched_footer_wins.segments[1].suffix, None);

    Ok(())
}

#[cfg(unix)]
#[test]
fn executes_remote_usage_and_context_shell_script_end_to_end_across_missing_fresh_and_stale_cache()
-> TestResult {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use owo_mux_core::{
        build_remote_usage_cache_script_with_options, current_epoch_ms,
        parse_collected_usage_and_context_output,
    };

    let root = std::env::temp_dir().join(format!(
        "owo-mux-remote-sh-probe-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let fake_home = root.join("home");
    let local_bin = fake_home.join(".local/bin");
    let real_repo = root.join("real-disk/user's repo");
    let alias_parent = root.join("alias-parent");
    let alias_repo = alias_parent.join("user's repo");
    let cid = "cccc1111-dddd-2222-eeee-3333ffff4444";
    let cache_dir = fake_home.join(".gemini/antigravity-cli/cache");
    let logs_dir = fake_home.join(format!(
        ".gemini/antigravity-cli/brain/{cid}/.system_generated/logs"
    ));
    let agy_invoked_marker = root.join("agy-invoked.txt");

    fs::create_dir_all(&local_bin)?;
    fs::create_dir_all(&real_repo)?;
    fs::create_dir_all(&alias_parent)?;
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&logs_dir)?;
    symlink(&real_repo, &alias_repo)?;

    let fake_agy = local_bin.join("agy");
    let fake_agy_script = format!(
        "#!/bin/sh\necho invoked >> '{}'\nprintf '%s\\n' '{{\"status\":\"SUCCESS\",\"command\":{{\"name\":\"usage\",\"data\":{{\"groups\":[{{\"name\":\"Gemini Models\",\"buckets\":[{{\"window\":\"weekly\",\"remaining_fraction\":0.5,\"reset_time\":\"2099-01-08T00:00:00Z\"}},{{\"window\":\"5h\",\"remaining_fraction\":0.75,\"reset_time\":\"2099-01-01T05:00:00Z\"}}]}}]}}}}}}'\n",
        agy_invoked_marker.to_string_lossy()
    );
    fs::write(&fake_agy, fake_agy_script)?;
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755))?;

    let mut conv_map = BTreeMap::new();
    conv_map.insert(
        alias_repo.to_string_lossy().into_owned(),
        JsonValue::String(cid.into()),
    );
    fs::write(
        cache_dir.join("last_conversations.json"),
        JsonValue::Object(conv_map).to_json_string(),
    )?;
    fs::write(
        logs_dir.join("transcript.jsonl"),
        "{\"model\":\"gemini-4-neon-high\",\"input_tokens\":7659,\"cache_read_tokens\":74638}\n",
    )?;

    let script =
        build_remote_usage_cache_script_with_options(Some(&real_repo.to_string_lossy()), true);
    let run_probe = || -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("OWO_HOME")
            .output()?;
        assert!(output.status.success(), "sh probe failed: {:?}", output);
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };

    let stdout_missing = run_probe()?;
    let parsed_missing = parse_collected_usage_and_context_output(&stdout_missing, 0);
    assert_eq!(parsed_missing.usage_cache, UsageCacheState::Missing);
    assert!(parsed_missing.agy_usage_attempted);
    let agy_usage = parsed_missing
        .agy_usage
        .ok_or("expected agy usage when cache missing")?;
    assert!((agy_usage.five_hour_percent - 25.0).abs() < 0.05);
    assert!((agy_usage.seven_day_percent - 50.0).abs() < 0.05);
    let agy_ctx = parsed_missing
        .agy_context
        .ok_or("expected agy context via remote python3 probe")?;
    assert_eq!(agy_ctx.context_used_percent, 8);
    assert_eq!(agy_ctx.formatted_tokens, "82k");
    assert_eq!(agy_ctx.model_label.as_deref(), Some("Gemini 4 Neon·high"));
    assert!(agy_invoked_marker.exists());

    fs::remove_file(&agy_invoked_marker)?;
    let usage_file = fake_home.join("context/cache/usage.txt");
    if let Some(parent) = usage_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let now_secs = (current_epoch_ms() / 1_000) as i64;
    fs::write(
        &usage_file,
        format!("{}\t12\t4h10m\t7\t6d2h\t5\n", now_secs - 10),
    )?;
    let stdout_fresh = run_probe()?;
    let parsed_fresh = parse_collected_usage_and_context_output(&stdout_fresh, 0);
    assert!(!parsed_fresh.agy_usage_attempted);
    assert!(!agy_invoked_marker.exists());
    assert!(matches!(
        parsed_fresh.usage_cache,
        UsageCacheState::Available(AgentUsageMetrics {
            pace_percent: 5,
            ..
        })
    ));
    assert!(parsed_fresh.agy_context.is_some());

    fs::write(
        &usage_file,
        format!("{}\t12\t4h10m\t7\t6d2h\t5\n", now_secs - 400),
    )?;
    let stdout_stale = run_probe()?;
    let parsed_stale = parse_collected_usage_and_context_output(&stdout_stale, 0);
    assert!(parsed_stale.agy_usage_attempted);
    assert!(parsed_stale.agy_usage.is_some());
    assert!(agy_invoked_marker.exists());

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn parses_agy_disabled_five_hour_window_and_multi_pool_quota_snapshot() -> TestResult {
    use owo_mux_core::{
        AgyQuotaPoolKind, QuotaWindowState, parse_agy_usage_json, parse_agy_usage_pools_json,
        select_agy_quota_pool_for_model,
    };

    let now_epoch = 1_796_658_800;
    let payload = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.0, "reset_time": "2026-12-10T15:50:01Z"},
                            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 1, "disabled": true, "reset_time": "1970-01-01T00:00:00Z"}
                        ]
                    },
                    {
                        "name": "Claude and GPT models",
                        "buckets": [
                            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.96, "reset_time": "2026-12-11T12:00:00Z"},
                            {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z"}
                        ]
                    }
                ]
            }
        }
    }"#;

    let snapshot = parse_agy_usage_pools_json(payload, now_epoch)
        .ok_or("expected multi-pool agy quota snapshot")?;
    assert_eq!(snapshot.epoch_secs, now_epoch);
    assert_eq!(snapshot.pools.len(), 2);

    let gem = select_agy_quota_pool_for_model(&snapshot, Some("gemini-4-neon-high"))
        .ok_or("expected Gemini pool")?;
    assert_eq!(gem.kind, AgyQuotaPoolKind::Gemini);
    assert_eq!(gem.badge(), "Gem");
    assert_eq!(gem.five_hour_state, QuotaWindowState::Disabled);
    assert_eq!(gem.seven_day_state, QuotaWindowState::Active(100));
    assert!(gem.usage.five_hour_disabled);
    assert_eq!(
        gem.usage.five_hour_window_state(),
        QuotaWindowState::Disabled
    );
    assert_eq!(gem.usage.five_hour_reset, "");
    assert!((gem.usage.seven_day_percent - 100.0).abs() < 0.05);

    let third_party = select_agy_quota_pool_for_model(&snapshot, Some("claude-opus-5-5-high"))
        .ok_or("expected 3P pool for claude")?;
    assert_eq!(third_party.kind, AgyQuotaPoolKind::ThirdParty);
    assert_eq!(third_party.badge(), "3P");
    assert_eq!(third_party.five_hour_state, QuotaWindowState::Active(0));
    assert_eq!(third_party.seven_day_state, QuotaWindowState::Active(4));
    assert!(!third_party.usage.five_hour_disabled);

    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("Claude Opus 5.5·high")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::ThirdParty)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("gpt-5-codex")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::ThirdParty)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("o3-mini")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::ThirdParty)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("O4 Mini")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::ThirdParty)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("o1")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::ThirdParty)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("Gemini 4 Neon·high")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::Gemini)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, Some("pro1-custom-model")).map(|p| p.kind),
        Some(AgyQuotaPoolKind::Gemini)
    );
    assert_eq!(
        select_agy_quota_pool_for_model(&snapshot, None).map(|p| p.kind),
        Some(AgyQuotaPoolKind::Gemini)
    );

    let single = parse_agy_usage_json(payload, now_epoch).ok_or("expected single pool summary")?;
    assert!(single.five_hour_disabled);
    assert_eq!(single.five_hour_window_state(), QuotaWindowState::Disabled);
    assert!((single.seven_day_percent - 100.0).abs() < 0.05);

    let disabled_without_fraction = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.2, "reset_time": "2026-12-10T15:50:01Z"},
                            {"id": "gemini-5h", "window": "5h", "disabled": true}
                        ]
                    }
                ]
            }
        }
    }"#;
    let parsed_omitted = parse_agy_usage_pools_json(disabled_without_fraction, now_epoch)
        .ok_or("expected disabled bucket without remaining_fraction to parse")?;
    assert_eq!(
        parsed_omitted.pools[0].five_hour_state,
        QuotaWindowState::Disabled
    );
    assert!(parsed_omitted.pools[0].usage.five_hour_disabled);
    Ok(())
}

#[test]
fn projects_disabled_five_hour_window_as_dim_off_and_renders_inline_pool_badge() -> TestResult {
    use owo_mux_core::{
        AgySessionContext, SessionTelemetry, StatusBarInput, StatusBarSegmentKind,
        StatusBarSettings, StatusBarTone, project_status_bar,
        project_status_bar_with_context_and_pool,
    };

    let disabled_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 0.0,
        five_hour_reset: String::new(),
        seven_day_percent: 100.0,
        seven_day_reset: "3d4h".into(),
        pace_percent: -52,
        five_hour_disabled: true,
        five_hour_unavailable: false,
    });

    let plain_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_subagents: false,
            show_system_summary: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &disabled_usage,
        now_epoch_secs: 1_010,
        keep_alive_enabled: false,
        active_host_label: None,
        system_metrics: None,
    })
    .ok_or("expected visible disabled 5h view")?;
    assert_eq!(
        plain_view.segments[0].kind,
        StatusBarSegmentKind::FiveHourQuota
    );
    assert_eq!(plain_view.segments[0].prefix, "5h");
    assert_eq!(plain_view.segments[0].value, "off");
    assert_eq!(plain_view.segments[0].suffix, None);
    assert_eq!(plain_view.segments[0].tone, StatusBarTone::Dim);
    assert_eq!(plain_view.plain_text(), "5h off · 7d 100% (3d) · pace -52%");

    let agy_ctx = AgySessionContext {
        context_used_percent: 12,
        context_tokens: 120_000,
        formatted_tokens: "120k".into(),
        model_label: Some("Gemini 4 Neon·high".into()),
    };
    let gem_view = project_status_bar_with_context_and_pool(
        &StatusBarInput {
            settings: StatusBarSettings {
                show_system_summary: false,
                ..StatusBarSettings::default()
            },
            telemetry: SessionTelemetry::default(),
            usage: &disabled_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        Some(&agy_ctx),
        Some("Gem"),
    )
    .ok_or("expected Gemini pool status bar view")?;
    assert_eq!(gem_view.segments[2].kind, StatusBarSegmentKind::QuotaPool);
    assert_eq!(gem_view.segments[2].prefix, "");
    assert_eq!(gem_view.segments[2].value, "Gem");
    assert_eq!(gem_view.segments[2].tone, StatusBarTone::Dim);
    assert_eq!(
        gem_view.segments[3].kind,
        StatusBarSegmentKind::FiveHourQuota
    );
    assert_eq!(gem_view.segments[3].value, "off");
    assert_eq!(gem_view.segments[3].tone, StatusBarTone::Dim);
    assert_eq!(
        gem_view.plain_text(),
        "Gemini 4 Neon·high · ctx 12% 120k · Gem · 5h off · 7d 100% (3d) · pace -52%"
    );

    let missing_view = project_status_bar_with_context_and_pool(
        &StatusBarInput {
            settings: StatusBarSettings {
                show_context_window: false,
                show_subagents: false,
                show_system_summary: false,
                ..StatusBarSettings::default()
            },
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        None,
        Some("Gem"),
    )
    .ok_or("expected plan unavailable view")?;
    assert_eq!(missing_view.plain_text(), "plan n/a");
    assert!(
        missing_view
            .segments
            .iter()
            .all(|seg| seg.kind != StatusBarSegmentKind::QuotaPool)
    );
    Ok(())
}

#[test]
fn maps_agents_to_quota_providers_builds_isolated_remote_scripts_and_caches_snapshots() -> TestResult
{
    use owo_mux_core::{
        AgyQuotaPoolKind, AgyUsageThrottleCache, DetectedAgentKind, QuotaProvider,
        build_remote_usage_cache_script_for_provider, parse_agy_usage_pools_json,
        quota_provider_for_agent,
    };

    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::ClaudeCode),
        QuotaProvider::Claude
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::GeminiAntigravity),
        QuotaProvider::Antigravity
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Codex),
        QuotaProvider::Codex
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::GeminiCli),
        QuotaProvider::None
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::OpenCli),
        QuotaProvider::None
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Shell),
        QuotaProvider::None
    );

    let claude_script =
        build_remote_usage_cache_script_for_provider(None, QuotaProvider::Claude, true);
    assert!(claude_script.contains("===USAGE==="));
    assert!(!claude_script.contains("===AGY_USAGE==="));

    let agy_script = build_remote_usage_cache_script_for_provider(
        Some("/work/repo"),
        QuotaProvider::Antigravity,
        true,
    );
    assert!(agy_script.contains("===AGY_USAGE==="));
    assert!(agy_script.contains("===AGY_CONTEXT==="));
    assert!(!agy_script.contains("NEED_AGY_USAGE=0"));

    let shell_script =
        build_remote_usage_cache_script_for_provider(None, QuotaProvider::None, true);
    assert!(!shell_script.contains("===USAGE==="));
    assert!(!shell_script.contains("===AGY_USAGE==="));

    let payload = r#"{
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.1, "reset_time": "2026-12-10T15:50:01Z"},
                            {"id": "gemini-5h", "window": "5h", "disabled": true, "remaining_fraction": 1}
                        ]
                    },
                    {
                        "name": "Claude and GPT models",
                        "buckets": [
                            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.95, "reset_time": "2026-12-11T15:50:01Z"},
                            {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z"}
                        ]
                    }
                ]
            }
        }
    }"#;
    let snapshot =
        parse_agy_usage_pools_json(payload, 1_796_658_800).ok_or("expected multi-pool snapshot")?;
    let mut cache = AgyUsageThrottleCache::default();
    let host = HostId::new("local");
    assert!(cache.try_begin_probe(&host, 5_000));
    cache.finish_probe_snapshot(&host, true, Some(snapshot.clone()), 5_000);
    let cached = cache
        .cached_snapshot(&host)
        .ok_or("expected cached snapshot")?;
    assert_eq!(cached.pools.len(), 2);
    assert_eq!(cached.pools[0].kind, AgyQuotaPoolKind::Gemini);
    assert_eq!(cached.pools[1].kind, AgyQuotaPoolKind::ThirdParty);
    assert!(!cache.try_begin_probe(&host, 5_020));
    cache.clear_all_cooldowns();
    assert!(cache.cached_snapshot(&host).is_some());
    assert!(cache.try_begin_probe(&host, 5_020));
    Ok(())
}

#[test]
fn extracts_agy_conversation_uuid_from_argv_and_ps_tree_with_strict_validation() -> TestResult {
    use owo_mux_core::{
        extract_agy_conversation_id_from_argv, extract_agy_conversation_id_from_ps_tree,
    };

    let uuid_a = "11111111-2222-3333-4444-555555555555";
    let uuid_b = "abcdef01-2345-6789-abcd-ef0123456789";
    let uuid_c = "9999aaaa-bbbb-cccc-dddd-eeeeffff0000";

    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!("agy --conversation={uuid_a}")).as_deref(),
        Some(uuid_a)
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!(
            "/usr/local/bin/agy --model gemini-4-neon --conversation {uuid_b} --verbose"
        ))
        .as_deref(),
        Some(uuid_b)
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!("agy --conversation=\"{uuid_c}\""))
            .as_deref(),
        Some(uuid_c)
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!("agy --conversation '{uuid_a}'")).as_deref(),
        Some(uuid_a)
    );

    assert_eq!(
        extract_agy_conversation_id_from_argv("agy --conversation=../escape"),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv("agy --conversation=11111111/22222222"),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv("agy --conversation=short1"),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv("agy --conversation=--------"),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv("agy --conversation=zzzzzzzz-1111-2222"),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!("agy -c {uuid_a}")),
        None
    );
    let oversized = "a".repeat(65);
    assert_eq!(
        extract_agy_conversation_id_from_argv(&format!("agy --conversation={oversized}")),
        None
    );

    let ps_tree = format!(
        "\
  100     1 /bin/zsh
  101   100 /bin/zsh
  201   101 /usr/local/bin/node /opt/agy/cli.js --conversation={uuid_a}
  102   100 /bin/zsh
  202   102 /bin/sh -c agy
  302   202 /usr/local/bin/agy --conversation {uuid_b}
  103   100 /usr/local/bin/agy --conversation={uuid_c}
  104   100 /bin/zsh
  204   104 vim README.md
"
    );
    assert_eq!(
        extract_agy_conversation_id_from_ps_tree(&ps_tree, 101).as_deref(),
        Some(uuid_a)
    );
    assert_eq!(
        extract_agy_conversation_id_from_ps_tree(&ps_tree, 102).as_deref(),
        Some(uuid_b)
    );
    assert_eq!(
        extract_agy_conversation_id_from_ps_tree(&ps_tree, 103).as_deref(),
        Some(uuid_c)
    );
    assert_eq!(
        extract_agy_conversation_id_from_ps_tree(&ps_tree, 104),
        None
    );
    assert_eq!(
        extract_agy_conversation_id_from_ps_tree(&ps_tree, 999),
        None
    );
    Ok(())
}

#[test]
fn binds_parallel_agy_panes_by_uuid_and_breaks_symlink_fallback_ties_by_newest_transcript()
-> TestResult {
    use std::thread;
    use std::time::Duration;

    use owo_mux_core::{
        load_agy_session_context_from_home, load_agy_session_context_from_home_with_conversation,
        resolve_agy_conversation_ids_from_map,
    };

    let root = std::env::temp_dir().join(format!(
        "owo-mux-agy-parallel-uuid-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let real_repo = root.join("real-vol/shared-repo");
    let alias_parent = root.join("alias-vol");
    let alias_repo = alias_parent.join("shared-repo");
    let cid_older = "1111aaaa-2222-3333-4444-555566667777";
    let cid_newer = "9999ffff-8888-7777-6666-555544443333";
    let cid_pane_3 = "deadbeef-0000-1111-2222-333344445555";

    let cache_dir = root.join(".gemini/antigravity-cli/cache");
    let logs_older = root.join(format!(
        ".gemini/antigravity-cli/brain/{cid_older}/.system_generated/logs"
    ));
    let logs_newer = root.join(format!(
        ".gemini/antigravity-cli/brain/{cid_newer}/.system_generated/logs"
    ));
    let logs_pane_3 = root.join(format!(
        ".gemini/antigravity-cli/brain/{cid_pane_3}/.system_generated/logs"
    ));

    fs::create_dir_all(&real_repo)?;
    fs::create_dir_all(&alias_parent)?;
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&logs_older)?;
    fs::create_dir_all(&logs_newer)?;
    fs::create_dir_all(&logs_pane_3)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_repo, &alias_repo)?;
    #[cfg(not(unix))]
    fs::create_dir_all(&alias_repo)?;

    fs::write(
        logs_older.join("transcript.jsonl"),
        "{\"model\":\"gemini-4-neon-high\",\"input_tokens\":20000,\"cache_read_tokens\":100000}\n",
    )?;
    thread::sleep(Duration::from_millis(25));
    fs::write(
        logs_newer.join("transcript.jsonl"),
        "{\"model\":\"claude-opus-5-5-high\",\"input_tokens\":40000,\"cache_read_tokens\":400000}\n",
    )?;
    fs::write(
        logs_pane_3.join("transcript.jsonl"),
        "{\"model\":\"gemini-3-pro\",\"input_tokens\":5000,\"cache_read_tokens\":65000}\n",
    )?;

    let mut conv_map = BTreeMap::new();
    conv_map.insert(
        alias_repo.to_string_lossy().into_owned(),
        JsonValue::String(cid_older.into()),
    );
    conv_map.insert(
        real_repo.to_string_lossy().into_owned(),
        JsonValue::String(cid_newer.into()),
    );
    let map_json = JsonValue::Object(conv_map).to_json_string();
    fs::write(cache_dir.join("last_conversations.json"), &map_json)?;

    let real_canon = fs::canonicalize(&real_repo)?.to_string_lossy().into_owned();
    let all_ids = resolve_agy_conversation_ids_from_map(
        &map_json,
        &alias_repo.to_string_lossy(),
        Some(&real_canon),
        |key| {
            fs::canonicalize(key)
                .ok()
                .and_then(|p| p.to_str().map(ToString::to_string))
        },
    );
    assert_eq!(all_ids.len(), 2);
    assert!(all_ids.iter().any(|id| id == cid_older));
    assert!(all_ids.iter().any(|id| id == cid_newer));

    let fallback_ctx = load_agy_session_context_from_home(&root, &alias_repo.to_string_lossy())
        .ok_or("expected newest transcript via symlink tie-break")?;
    assert_eq!(fallback_ctx.context_used_percent, 44);
    assert_eq!(fallback_ctx.formatted_tokens, "440k");
    assert_eq!(
        fallback_ctx.model_label.as_deref(),
        Some("Claude Opus 5.5·high")
    );

    let pane_1 = load_agy_session_context_from_home_with_conversation(
        &root,
        &real_repo.to_string_lossy(),
        Some(cid_older),
    )
    .ok_or("expected pane 1 distinct context")?;
    let pane_2 = load_agy_session_context_from_home_with_conversation(
        &root,
        &real_repo.to_string_lossy(),
        Some(cid_newer),
    )
    .ok_or("expected pane 2 distinct context")?;
    let pane_3 = load_agy_session_context_from_home_with_conversation(
        &root,
        &real_repo.to_string_lossy(),
        Some(cid_pane_3),
    )
    .ok_or("expected pane 3 distinct context")?;

    assert_eq!(pane_1.context_used_percent, 12);
    assert_eq!(pane_1.formatted_tokens, "120k");
    assert_eq!(pane_2.context_used_percent, 44);
    assert_eq!(pane_2.formatted_tokens, "440k");
    assert_eq!(pane_3.context_used_percent, 7);
    assert_eq!(pane_3.formatted_tokens, "70k");

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn parses_codex_rollout_tail_and_loads_from_home_with_last_token_usage_and_rate_limits()
-> TestResult {
    use owo_mux_core::{load_codex_session_telemetry_from_home, parse_codex_rollout_tail};

    let now_epoch: i64 = 1_796_350_000;
    let rollout_jsonl = r#"truncated-head-bytes"}
{"timestamp":"2026-12-04T09:00:00Z","type":"session_meta","payload":{"id":"sess-1","cwd":"/workspace/codex-app","model":"gpt-5.3-codex"}}
{"timestamp":"2026-12-04T09:01:00Z","type":"turn_context","payload":{"cwd":"/workspace/codex-app","model":"gpt-5.3-codex","effort":"high"}}
{"timestamp":"2026-12-04T09:02:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500000,"cached_input_tokens":400000,"output_tokens":12000,"total_tokens":512000},"last_token_usage":{"input_tokens":64000,"cached_input_tokens":48000,"output_tokens":1200,"total_tokens":65200},"model_context_window":258400},"rate_limits":{"primary":{"used_percent":18.4,"window_minutes":300,"resets_at":1796362600},"secondary":{"used_percent":24.6,"window_minutes":10080,"resets_at":1796868400}}}}
{"timestamp":"2026-12-04T09:03:00Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}
"#;

    let parsed = parse_codex_rollout_tail(rollout_jsonl).ok_or("expected codex telemetry")?;
    let ctx = parsed.context.as_ref().ok_or("expected codex context")?;
    assert_eq!(ctx.context_tokens, 65_200);
    assert_eq!(ctx.context_window, 258_400);
    // Matches codex-rs BASELINE_TOKENS = 12_000: (65_200 - 12_000) / (258_400 - 12_000) = 21.59% -> 22%.
    assert_eq!(ctx.context_used_percent, 22);
    assert_eq!(ctx.formatted_tokens, "65k");
    assert_eq!(ctx.model_label.as_deref(), Some("GPT 5.3 Codex"));
    assert_eq!(ctx.effort_label.as_deref(), Some("high"));

    let usage = parsed
        .to_usage_metrics(now_epoch)
        .ok_or("expected codex quota metrics")?;
    assert!(!usage.five_hour_disabled);
    assert!((usage.five_hour_percent - 18.4).abs() < 0.05);
    assert_eq!(usage.five_hour_reset, "3h30m");
    assert!((usage.seven_day_percent - 24.6).abs() < 0.05);
    assert_eq!(usage.seven_day_reset, "6d");

    // In OpenAI's API, cached_input_tokens is a subset of input_tokens: fallback uses input + output, never input + cached.
    let input_and_cached_no_total = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":50000,"cached_input_tokens":40000,"output_tokens":1200},"model_context_window":200000}}}"#;
    let parsed_no_total = parse_codex_rollout_tail(input_and_cached_no_total)
        .ok_or("expected codex telemetry without total_tokens")?;
    let ctx2 = parsed_no_total
        .context
        .as_ref()
        .ok_or("expected context without total_tokens")?;
    assert_eq!(ctx2.context_tokens, 51_200);
    // (51_200 - 12_000) / (200_000 - 12_000) = 20.85% -> 21%.
    assert_eq!(ctx2.context_used_percent, 21);
    assert!(parsed_no_total.to_usage_metrics(now_epoch).is_none());

    assert!(parse_codex_rollout_tail("").is_none());
    assert!(parse_codex_rollout_tail("{\"type\":\"user\",\"content\":\"hello\"}\n").is_none());

    let root = std::env::temp_dir().join(format!("owo-mux-codex-home-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("workspace/demo");
    let sessions_dir = root.join(".codex/sessions/2026/12/04");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&sessions_dir)?;
    let rollout_path = sessions_dir.join("rollout-2026-12-04T09-00-00-abc.jsonl");
    fs::write(
        &rollout_path,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":{},\"model\":\"gpt-5.3-codex\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":51680,\"cached_input_tokens\":40000,\"total_tokens\":51680}},\"model_context_window\":258400}},\"rate_limits\":{{\"primary\":{{\"used_percent\":12,\"resets_at\":1796362600}},\"secondary\":{{\"used_percent\":30,\"resets_at\":1796868400}}}}}}}}\n",
            JsonValue::String(repo_dir.to_string_lossy().into_owned()).to_json_string()
        ),
    )?;

    let loaded = load_codex_session_telemetry_from_home(&root, &repo_dir.to_string_lossy())
        .ok_or("expected codex session loaded from home")?;
    let loaded_ctx = loaded.context.as_ref().ok_or("expected loaded codex ctx")?;
    // (51_680 - 12_000) / (258_400 - 12_000) = 16.10% -> 16%.
    assert_eq!(loaded_ctx.context_used_percent, 16);
    assert_eq!(loaded_ctx.formatted_tokens, "52k");
    assert!(loaded.to_usage_metrics(now_epoch).is_some());

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn parses_claude_transcript_tail_and_loads_from_home_for_200k_and_1m_models() -> TestResult {
    use owo_mux_core::{load_claude_session_context_from_home, parse_claude_transcript_tail};

    let jsonl_1m = r#"partial-head-chunk"}
{"type":"user","message":{"role":"user","content":"ignored prose"}}
{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","usage":{"input_tokens":500,"cache_creation_input_tokens":0,"cache_read_input_tokens":500}}}
{"type":"assistant","message":{"model":"claude-opus-4-6","role":"assistant","usage":{"input_tokens":2000,"cache_creation_input_tokens":18000,"cache_read_input_tokens":180000,"output_tokens":750}}}
{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","usage":{"input_tokens":100,"cache_creation_input_tokens":0,"cache_read_input_tokens":100}}}
"#;
    let parsed_1m = parse_claude_transcript_tail(jsonl_1m).ok_or("expected claude 1m context")?;
    assert_eq!(parsed_1m.context_tokens, 200_000);
    assert_eq!(parsed_1m.context_window, 1_000_000);
    assert_eq!(parsed_1m.context_percent(), Some(20));
    assert_eq!(parsed_1m.formatted_tokens, "200k");
    assert_eq!(parsed_1m.model_label.as_deref(), Some("Claude Opus 4.6"));

    let jsonl_200k = r#"{"type":"assistant","message":{"model":"claude-sonnet-4-5-20250929","usage":{"input_tokens":10000,"cache_creation_input_tokens":20000,"cache_read_input_tokens":70000}}}"#;
    let parsed_200k =
        parse_claude_transcript_tail(jsonl_200k).ok_or("expected claude 200k context")?;
    assert_eq!(parsed_200k.context_tokens, 100_000);
    assert_eq!(parsed_200k.context_window, 200_000);
    assert_eq!(parsed_200k.context_percent(), Some(50));
    assert_eq!(parsed_200k.formatted_tokens, "100k");
    assert_eq!(
        parsed_200k.model_label.as_deref(),
        Some("Claude Sonnet 4.5")
    );

    assert!(parse_claude_transcript_tail("").is_none());
    assert!(
        parse_claude_transcript_tail(
            r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":0}}}"#
        )
        .is_none()
    );

    let root =
        std::env::temp_dir().join(format!("owo-mux-claude-home-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("workspace/my_repo");
    fs::create_dir_all(&repo_dir)?;
    let encoded_dir = repo_dir
        .to_string_lossy()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();
    let project_dir = root.join(".claude/projects").join(encoded_dir);
    fs::create_dir_all(&project_dir)?;
    fs::write(project_dir.join("session-1.jsonl"), jsonl_1m)?;

    let loaded = load_claude_session_context_from_home(&root, &repo_dir.to_string_lossy(), None)
        .ok_or("expected claude context from home")?;
    assert_eq!(loaded.formatted_tokens, "200k");

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn codex_context_window_comes_only_from_its_own_model_context_window() -> TestResult {
    use owo_mux_core::parse_codex_rollout_tail;

    let with_window = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":100000},"model_context_window":400000}}}"#;
    let ctx = parse_codex_rollout_tail(with_window)
        .and_then(|t| t.context)
        .ok_or("expected codex context with window")?;
    assert_eq!(ctx.context_window, 400_000);
    // (100_000 - 12_000) / (400_000 - 12_000) = 22.68% -> 23%.
    assert_eq!(ctx.context_percent(), Some(23));

    let without_window = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":100000}}}}"#;
    let ctx_unknown = parse_codex_rollout_tail(without_window)
        .and_then(|t| t.context)
        .ok_or("expected codex context without window")?;
    assert_eq!(ctx_unknown.context_tokens, 100_000);
    assert_eq!(ctx_unknown.context_window, 0);
    assert_eq!(ctx_unknown.context_percent(), None);
    assert_eq!(
        ctx_unknown.to_session_telemetry().context_used_percent,
        None
    );
    assert_eq!(
        ctx_unknown.to_session_telemetry().context_tokens,
        Some(100_000)
    );
    Ok(())
}

#[test]
fn gemini_cli_unknown_window_renders_ctx_dashes_with_token_count() -> TestResult {
    use owo_mux_core::{
        DetectedAgentKind, SessionTelemetry, StatusBarInput, StatusBarSettings, UsageCacheState,
        merge_session_telemetry_with_structured, parse_gemini_cli_chat_usage,
        project_status_bar_for_agent,
    };

    let chat_json =
        r#"{"messages":[{"type":"gemini","model":"gemini-2.5-pro","tokens":{"input":140000}}]}"#;
    let snapshot = parse_gemini_cli_chat_usage(chat_json).ok_or("expected gemini cli context")?;
    let telemetry =
        merge_session_telemetry_with_structured(SessionTelemetry::default(), Some(&snapshot));
    assert_eq!(telemetry.context_used_percent, None);
    assert_eq!(telemetry.context_tokens, Some(140_000));

    let view = project_status_bar_for_agent(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry,
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::GeminiCli,
        None,
        None,
    )
    .ok_or("expected gemini cli view")?;
    assert!(
        view.plain_text().contains("ctx -- 140k"),
        "unexpected view: {}",
        view.plain_text()
    );
    Ok(())
}

#[test]
fn claude_panes_in_one_cwd_read_their_own_session_transcript() -> TestResult {
    use owo_mux_core::{
        DetectedAgentKind, StatusBarInput, StatusBarSettings,
        extract_claude_session_id_from_ps_tree, load_claude_session_context_from_home,
        load_claude_transcript_tail_from_home, merge_session_telemetry_with_structured,
        project_status_bar_for_agent,
    };

    let pane_a = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
    let pane_b = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
    let ps_tree = format!(
        "  100     1 -zsh\n  101   100 node /opt/bin/claude --settings {{}} --session-id {pane_a} fix\n  \
         200     1 -zsh\n  201   200 claude --session-id={pane_b}\n  300     1 -zsh\n  301   300 claude --resume\n  \
         400     1 -zsh\n  401   400 claude --session-id ../../etc/passwd\n  \
         402   101 claude -p --session-id {pane_b} nested\n"
    );
    assert_eq!(
        extract_claude_session_id_from_ps_tree(&ps_tree, 100).as_deref(),
        Some(pane_a)
    );
    assert_eq!(
        extract_claude_session_id_from_ps_tree(&ps_tree, 200).as_deref(),
        Some(pane_b)
    );
    assert_eq!(extract_claude_session_id_from_ps_tree(&ps_tree, 300), None);
    assert_eq!(extract_claude_session_id_from_ps_tree(&ps_tree, 400), None);

    let turn = |tokens: u64| {
        format!(
            r#"{{"type":"assistant","message":{{"model":"claude-opus-4-6","usage":{{"input_tokens":{tokens},"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#
        )
    };
    let root =
        std::env::temp_dir().join(format!("owo-mux-claude-bind-test-{}", std::process::id()));
    if let Err(err) = fs::remove_dir_all(&root)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(err.into());
    }
    let repo_dir = root.join("workspace/shared_repo");
    fs::create_dir_all(&repo_dir)?;
    let cwd = repo_dir.to_string_lossy().to_string();
    let slug: String = cwd
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let project_dir = root.join(".claude/projects").join(slug);
    fs::create_dir_all(&project_dir)?;
    fs::write(project_dir.join(format!("{pane_a}.jsonl")), turn(10_000))?;
    // Pane B's transcript is written last, so it is the newest file in the shared project folder.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(project_dir.join(format!("{pane_b}.jsonl")), turn(90_000))?;

    let a = load_claude_session_context_from_home(&root, &cwd, Some(pane_a))
        .ok_or("expected pane A context")?;
    let b = load_claude_session_context_from_home(&root, &cwd, Some(pane_b))
        .ok_or("expected pane B context")?;
    assert_eq!(a.context_tokens, 10_000);
    assert_eq!(b.context_tokens, 90_000);
    // A bound pane whose transcript is not written yet shows nothing rather than another pane's numbers.
    assert!(
        load_claude_session_context_from_home(
            &root,
            &cwd,
            Some("cccccccc-3333-4333-8333-cccccccccccc")
        )
        .is_none()
    );
    // Copy as Markdown (#375) reads only the bound pane's own transcript.
    assert_eq!(
        load_claude_transcript_tail_from_home(&root, &cwd, pane_a, 1 << 20),
        Some(turn(10_000))
    );
    assert_eq!(
        load_claude_transcript_tail_from_home(&root, &cwd, "../../etc/passwd", 1 << 20),
        None
    );
    // Adopted or external sessions with no bound id keep the newest-transcript fallback.
    let unbound =
        load_claude_session_context_from_home(&root, &cwd, None).ok_or("expected fallback")?;
    assert_eq!(unbound.context_tokens, 90_000);
    fs::remove_dir_all(&root)?;

    let view = project_status_bar_for_agent(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: merge_session_telemetry_with_structured(Default::default(), Some(&a)),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::ClaudeCode,
        None,
        None,
    )
    .ok_or("expected claude view")?;
    assert!(
        view.plain_text()
            .starts_with("Claude Opus 4.6 · ctx 1% 10k"),
        "inferred 1M window must render ctx 1% with tokens: {}",
        view.plain_text()
    );
    // When a transcript has no known window (`context_percent() == None`), preserve its token count alongside the statusline %.
    let mut unknown_window_snapshot = a.clone();
    unknown_window_snapshot.context_window = 0;
    unknown_window_snapshot.context_used_percent = 0;
    let with_statusline = merge_session_telemetry_with_structured(
        owo_mux_core::SessionTelemetry {
            context_used_percent: Some(42),
            ..Default::default()
        },
        Some(&unknown_window_snapshot),
    );
    assert_eq!(with_statusline.context_used_percent, Some(42));
    assert_eq!(with_statusline.context_tokens, Some(10_000));
    Ok(())
}

#[test]
fn parses_gemini_cli_chat_usage_and_loads_from_home() -> TestResult {
    use owo_mux_core::{load_gemini_cli_session_context_from_home, parse_gemini_cli_chat_usage};

    let chat_json = r#"{
        "sessionId": "gem-1",
        "messages": [
            {"type": "user", "content": "ignored"},
            {"type": "gemini", "model": "gemini-2.5-pro", "tokens": {"input": 50000, "output": 800, "cached": 30000}},
            {"type": "user", "content": "ignored 2"},
            {"type": "gemini", "model": "gemini-2.5-pro", "tokens": {"input": 140000, "output": 1200, "cached": 110000}}
        ]
    }"#;
    let parsed = parse_gemini_cli_chat_usage(chat_json).ok_or("expected gemini cli context")?;
    assert_eq!(parsed.context_tokens, 140_000);
    assert_eq!(parsed.context_window, 0);
    assert_eq!(parsed.context_percent(), None);
    assert_eq!(parsed.formatted_tokens, "140k");
    assert_eq!(parsed.model_label.as_deref(), Some("Gemini 2.5 Pro"));

    let usage_metadata_json = r#"{
        "model": "gemini-3-pro",
        "messages": [
            {"role": "model", "usageMetadata": {"promptTokenCount": 260000}}
        ]
    }"#;
    let parsed_meta =
        parse_gemini_cli_chat_usage(usage_metadata_json).ok_or("expected usageMetadata context")?;
    assert_eq!(parsed_meta.context_tokens, 260_000);
    assert_eq!(parsed_meta.context_percent(), None);
    assert_eq!(parsed_meta.model_label.as_deref(), Some("Gemini 3 Pro"));

    assert!(parse_gemini_cli_chat_usage("{\"messages\":[]}").is_none());
    assert!(parse_gemini_cli_chat_usage("not json").is_none());

    let root =
        std::env::temp_dir().join(format!("owo-mux-gemini-home-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("workspace/gem-repo");
    let chats_dir = root.join(".gemini/tmp/project-hash-1/chats");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&chats_dir)?;
    fs::write(
        root.join(".gemini/tmp/project-hash-1/.project_root"),
        repo_dir.to_string_lossy().as_bytes(),
    )?;
    fs::write(chats_dir.join("session-2026-12-04.json"), chat_json)?;

    let loaded = load_gemini_cli_session_context_from_home(&root, &repo_dir.to_string_lossy())
        .ok_or("expected gemini cli context from home")?;
    assert_eq!(loaded.context_percent(), None);
    assert_eq!(loaded.formatted_tokens, "140k");

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn projects_tailored_per_agent_statusline_layouts_and_per_field_telemetry_merge() -> TestResult {
    use owo_mux_core::{
        AgentContextSnapshot, DetectedAgentKind, SessionTelemetry, StatusBarInput,
        StatusBarSegmentKind, StatusBarSettings, StatusBarTone,
        merge_session_telemetry_with_structured, project_status_bar_for_agent,
    };

    let fresh_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 22.0,
        five_hour_reset: "3h10m".into(),
        seven_day_percent: 45.0,
        seven_day_reset: "5d2h".into(),
        pace_percent: 4,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let disabled_5h_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 0.0,
        five_hour_reset: String::new(),
        seven_day_percent: 60.0,
        seven_day_reset: "4d1h".into(),
        pace_percent: -10,
        five_hour_disabled: true,
        five_hour_unavailable: false,
    });
    let settings = StatusBarSettings::default();

    let structured_claude = AgentContextSnapshot {
        context_used_percent: 20,
        context_tokens: 200_000,
        context_window: 1_000_000,
        formatted_tokens: "200k".into(),
        model_label: Some("Claude Opus 4.6".into()),
        effort_label: Some("high".into()),
        raw_model: Some("claude-opus-4-6".into()),
        agent_session_id: None,
    };
    let merged_match = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(20),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        },
        Some(&structured_claude),
    );
    assert_eq!(merged_match.context_used_percent, Some(20));
    assert_eq!(merged_match.context_tokens, Some(200_000));
    assert_eq!(merged_match.model_label.as_deref(), Some("Claude Opus 4.6"));
    assert_eq!(merged_match.effort_label.as_deref(), Some("high"));

    let merged_conflict = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(42),
            ..SessionTelemetry::default()
        },
        Some(&structured_claude),
    );
    assert_eq!(merged_conflict.context_used_percent, Some(42));
    assert_eq!(merged_conflict.context_tokens, None);
    assert_eq!(
        merged_conflict.model_label.as_deref(),
        Some("Claude Opus 4.6")
    );

    let merged_within_tolerance = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(25),
            ..SessionTelemetry::default()
        },
        Some(&structured_claude),
    );
    assert_eq!(merged_within_tolerance.context_used_percent, Some(25));
    assert_eq!(merged_within_tolerance.context_tokens, Some(200_000));

    let merged_just_over_tolerance = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(26),
            ..SessionTelemetry::default()
        },
        Some(&structured_claude),
    );
    assert_eq!(merged_just_over_tolerance.context_used_percent, Some(26));
    assert_eq!(merged_just_over_tolerance.context_tokens, None);

    let unknown_window_snapshot = AgentContextSnapshot {
        context_used_percent: 0,
        context_tokens: 145_000,
        context_window: 0,
        formatted_tokens: "145k".into(),
        model_label: Some("GPT-5.3 Codex".into()),
        effort_label: None,
        raw_model: Some("gpt-5.3-codex".into()),
        agent_session_id: None,
    };
    let merged_unknown_window = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(33),
            ..SessionTelemetry::default()
        },
        Some(&unknown_window_snapshot),
    );
    assert_eq!(merged_unknown_window.context_used_percent, Some(33));
    assert_eq!(merged_unknown_window.context_tokens, Some(145_000));
    assert_eq!(
        merged_unknown_window.model_label.as_deref(),
        Some("GPT-5.3 Codex")
    );

    let zero_tokens_unknown_window = AgentContextSnapshot {
        context_used_percent: 0,
        context_tokens: 0,
        context_window: 0,
        formatted_tokens: "0".into(),
        model_label: Some("GPT-5.3 Codex".into()),
        effort_label: None,
        raw_model: Some("gpt-5.3-codex".into()),
        agent_session_id: None,
    };
    let merged_zero_unknown_window = merge_session_telemetry_with_structured(
        SessionTelemetry {
            context_used_percent: Some(33),
            ..SessionTelemetry::default()
        },
        Some(&zero_tokens_unknown_window),
    );
    assert_eq!(merged_zero_unknown_window.context_used_percent, Some(33));
    assert_eq!(merged_zero_unknown_window.context_tokens, None);

    let claude_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: merged_match,
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::ClaudeCode,
        None,
        None,
    )
    .ok_or("expected claude view")?;
    assert_eq!(
        claude_view.plain_text(),
        "Claude Opus 4.6·high · ctx 20% 200k · ⚡ 2 · 5h 22% (3h) · 7d 45% (5d) · pace +4% · CPU -- · RAM -- · Disk --"
    );

    let agy_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Gemini 4 Neon·high".into()),
                context_used_percent: Some(8),
                context_tokens: Some(82_000),
                active_subagents: Some(1),
                ..SessionTelemetry::default()
            },
            usage: &disabled_5h_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::GeminiAntigravity,
        None,
        Some("Gem"),
    )
    .ok_or("expected agy view")?;
    assert_eq!(
        agy_view.plain_text(),
        "Gemini 4 Neon·high · ctx 8% 82k · ⚡ 1 · Gem · 5h off · 7d 60% (4d) · pace -10% · CPU -- · RAM -- · Disk --"
    );

    let codex_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("GPT 5.3 Codex".into()),
                context_used_percent: Some(25),
                context_tokens: Some(65_200),
                active_subagents: Some(1),
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Codex,
        None,
        None,
    )
    .ok_or("expected codex view")?;
    assert_eq!(
        codex_view.plain_text(),
        "GPT 5.3 Codex · ctx 25% 65k · ⚡ 1 · 5h 22% (3h) · 7d 45% (5d) · pace +4% · CPU -- · RAM -- · Disk --"
    );

    let codex_api_only = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("GPT 5.3 Codex".into()),
                context_used_percent: Some(15),
                context_tokens: Some(30_000),
                ..SessionTelemetry::default()
            },
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Codex,
        None,
        None,
    )
    .ok_or("expected codex api-only view")?;
    assert_eq!(
        codex_api_only.plain_text(),
        "GPT 5.3 Codex · ctx 15% 30k · CPU -- · RAM -- · Disk --"
    );

    let gemini_cli_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Gemini 2.5 Pro".into()),
                context_used_percent: Some(14),
                context_tokens: Some(140_000),
                active_subagents: Some(2),
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::GeminiCli,
        None,
        Some("Gem"),
    )
    .ok_or("expected gemini cli view")?;
    assert_eq!(
        gemini_cli_view.plain_text(),
        "Gemini 2.5 Pro · ctx 14% 140k · ⚡ 2 · CPU -- · RAM -- · Disk --"
    );

    let open_cli_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Opus 4.6".into()),
                context_used_percent: Some(30),
                context_tokens: Some(60_000),
                session_cost_microdollars: Some(420_000),
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::OpenCli,
        None,
        None,
    )
    .ok_or("expected open cli view")?;
    assert_eq!(
        open_cli_view.plain_text(),
        "Opus 4.6 · ctx 30% 60k · $0.42 · CPU -- · RAM -- · Disk --"
    );
    let cost_seg = open_cli_view
        .segments
        .iter()
        .find(|seg| seg.kind == StatusBarSegmentKind::SessionCost)
        .ok_or("expected session cost segment")?;
    assert_eq!(cost_seg.value, "$0.42");
    assert_eq!(cost_seg.tone, StatusBarTone::Neutral);

    let shell_quiet = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry::default(),
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Shell,
        None,
        Some("Gem"),
    )
    .ok_or("expected quiet shell view")?;
    assert!(shell_quiet.segments.is_empty());
    assert_eq!(shell_quiet.plain_text(), "CPU -- · RAM -- · Disk --");

    let shell_with_subagents = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                active_subagents: Some(3),
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Shell,
        None,
        None,
    )
    .ok_or("expected shell view with explicit subagents")?;
    assert_eq!(shell_with_subagents.segments.len(), 1);
    assert_eq!(
        shell_with_subagents.segments[0].kind,
        StatusBarSegmentKind::Subagents
    );
    assert_eq!(
        shell_with_subagents.plain_text(),
        "⚡ 3 · CPU -- · RAM -- · Disk --"
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn executes_remote_agent_scripts_for_codex_claude_gemini_and_agy_without_prose_leakage()
-> TestResult {
    use std::process::Command;

    use owo_mux_core::{
        DetectedAgentKind, build_remote_usage_cache_script_for_agent,
        parse_collected_usage_and_context_output,
    };

    let root = std::env::temp_dir().join(format!(
        "owo-mux-remote-agents-sh-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let fake_home = root.join("home");
    let repo_dir = root.join("workspace/demo-repo");
    fs::create_dir_all(&fake_home)?;
    fs::create_dir_all(&repo_dir)?;
    let repo_str = repo_dir.to_string_lossy().into_owned();
    let secret_prose = "TOP_SECRET_CONVERSATION_PROSE_NEVER_EMIT";

    let codex_dir = fake_home.join(".codex/sessions/2026/12/04");
    fs::create_dir_all(&codex_dir)?;
    fs::write(
        codex_dir.join("rollout-2026-12-04T10-00-00-test.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":{},\"model\":\"gpt-5.3-codex\",\"effort\":\"high\"}}}}\n\
{{\"type\":\"user_message\",\"payload\":{{\"text\":\"{secret_prose}\"}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":64600,\"cached_input_tokens\":40000,\"total_tokens\":64600}},\"model_context_window\":258400}},\"rate_limits\":{{\"primary\":{{\"used_percent\":15.0,\"resets_at\":2099000000}},\"secondary\":{{\"used_percent\":28.0,\"resets_at\":2099500000}}}}}}}}\n",
            JsonValue::String(repo_str.clone()).to_json_string()
        ),
    )?;

    let encoded_claude_dir: String = repo_str
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let claude_dir = fake_home.join(".claude/projects").join(encoded_claude_dir);
    fs::create_dir_all(&claude_dir)?;
    fs::write(
        claude_dir.join("sess-1.jsonl"),
        format!(
            "{{\"type\":\"assistant\",\"message\":{{\"model\":\"claude-opus-4-6\",\"content\":\"{secret_prose}\",\"usage\":{{\"input_tokens\":5000,\"cache_creation_input_tokens\":15000,\"cache_read_input_tokens\":180000}}}}}}\n"
        ),
    )?;

    let gemini_chats_dir = fake_home.join(".gemini/tmp/hash-demo/chats");
    fs::create_dir_all(&gemini_chats_dir)?;
    fs::write(
        fake_home.join(".gemini/tmp/hash-demo/.project_root"),
        repo_str.as_bytes(),
    )?;
    fs::write(
        gemini_chats_dir.join("session-1.json"),
        format!(
            "{{\"messages\":[{{\"type\":\"user\",\"content\":\"{secret_prose}\"}},{{\"type\":\"gemini\",\"model\":\"gemini-2.5-pro\",\"content\":\"{secret_prose}\",\"tokens\":{{\"input\":180000}}}}]}}"
        ),
    )?;

    let run_sh = |script: &str| -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("OWO_HOME")
            .output()?;
        assert!(output.status.success(), "sh failed: {:?}", output);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            !stdout.contains(secret_prose),
            "remote probe must never emit conversation prose"
        );
        Ok(stdout)
    };

    let codex_script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::Codex,
        Some(&repo_str),
        None,
        None,
        true,
        false,
    );
    let codex_out = run_sh(&codex_script)?;
    let codex_parsed = parse_collected_usage_and_context_output(&codex_out, 1_796_350_000);
    let codex_tel = codex_parsed
        .codex_telemetry
        .ok_or("expected parsed remote codex telemetry")?;
    let codex_ctx = codex_tel.context.as_ref().ok_or("expected codex context")?;
    // (64_600 - 12_000) / (258_400 - 12_000) = 21.35% -> 21%.
    assert_eq!(codex_ctx.context_used_percent, 21);
    assert_eq!(codex_ctx.formatted_tokens, "65k");
    assert_eq!(codex_ctx.model_label.as_deref(), Some("GPT 5.3 Codex"));
    assert!(codex_tel.to_usage_metrics(1_796_350_000).is_some());

    let claude_script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::ClaudeCode,
        Some(&repo_str),
        None,
        None,
        true,
        false,
    );
    let claude_out = run_sh(&claude_script)?;
    let claude_parsed = parse_collected_usage_and_context_output(&claude_out, 0);
    let claude_ctx = claude_parsed
        .claude_context
        .ok_or("expected parsed remote claude context")?;
    assert_eq!(claude_ctx.context_percent(), Some(20));
    assert_eq!(claude_ctx.formatted_tokens, "200k");
    assert_eq!(claude_ctx.model_label.as_deref(), Some("Claude Opus 4.6"));

    let gemini_script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::GeminiCli,
        Some(&repo_str),
        None,
        None,
        false,
        false,
    );
    let gemini_out = run_sh(&gemini_script)?;
    let gemini_parsed = parse_collected_usage_and_context_output(&gemini_out, 0);
    let gemini_ctx = gemini_parsed
        .gemini_context
        .ok_or("expected parsed remote gemini cli context")?;
    assert_eq!(gemini_ctx.context_percent(), None);
    assert_eq!(gemini_ctx.formatted_tokens, "180k");
    assert_eq!(gemini_ctx.model_label.as_deref(), Some("Gemini 2.5 Pro"));

    let agy_injection_script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::GeminiAntigravity,
        Some(&repo_str),
        Some("%17; touch /pwned"),
        Some("bad/socket"),
        false,
        false,
    );
    assert!(!agy_injection_script.contains("touch /pwned"));
    assert!(!agy_injection_script.contains("bad/socket"));

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn projects_active_host_name_inside_status_bar_system_pill_with_empty_fallback() -> TestResult {
    use owo_mux_core::{
        CpuMetrics, MemoryMetrics, SessionTelemetry, StatusBarInput, StatusBarSettings,
        StorageVolume, SystemMetricsSnapshot, project_status_bar,
    };

    let snapshot = SystemMetricsSnapshot {
        host_id: HostId::new("local"),
        collected_at_epoch_secs: 2_000,
        cpu: CpuMetrics {
            global_percent: 11.0,
            per_core_percent: vec![11.0],
        },
        memory: MemoryMetrics {
            ram_used_bytes: 81,
            ram_total_bytes: 100,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
        },
        top_processes: Vec::new(),
        storage: vec![StorageVolume {
            mount_point: "/".into(),
            used_bytes: 89,
            total_bytes: 100,
        }],
        agent_usage: UsageCacheState::Missing,
        raw_cpu_ticks: None,
    };

    let local_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_5h_quota: false,
            show_7d_quota: false,
            show_pace: false,
            show_subagents: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 2_000,
        keep_alive_enabled: true,
        active_host_label: Some("Local"),
        system_metrics: Some(&snapshot),
    })
    .ok_or("expected local status bar view")?;
    let local_pill = local_view
        .system_pill
        .as_ref()
        .ok_or("expected local system pill")?;
    assert_eq!(local_pill.host_label.as_deref(), Some("Local"));
    assert_eq!(local_pill.label, "Local · CPU 11% · RAM 81% · Disk 89%");
    assert_eq!(
        local_view.plain_text(),
        "Local · CPU 11% · RAM 81% · Disk 89%"
    );
    assert_eq!(
        local_pill.tooltip,
        "Local · Click to open System Monitor (⌘S) · Keep Alive On"
    );

    let remote_view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_5h_quota: false,
            show_7d_quota: false,
            show_pace: false,
            show_subagents: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 2_000,
        keep_alive_enabled: false,
        active_host_label: Some("  devbox  "),
        system_metrics: Some(&snapshot),
    })
    .ok_or("expected remote status bar view")?;
    let remote_pill = remote_view
        .system_pill
        .as_ref()
        .ok_or("expected remote system pill")?;
    assert_eq!(remote_pill.host_label.as_deref(), Some("devbox"));
    assert_eq!(remote_pill.label, "devbox · CPU 11% · RAM 81% · Disk 89%");
    assert_eq!(
        remote_view.plain_text(),
        "devbox · CPU 11% · RAM 81% · Disk 89%"
    );
    assert_eq!(
        remote_pill.tooltip,
        "devbox · Click to open System Monitor (⌘S) · Keep Alive Off"
    );

    for missing_host in [None, Some(""), Some(" \t ")] {
        let fallback_view = project_status_bar(&StatusBarInput {
            settings: StatusBarSettings {
                show_context_window: false,
                show_5h_quota: false,
                show_7d_quota: false,
                show_pace: false,
                show_subagents: false,
                ..StatusBarSettings::default()
            },
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 2_000,
            keep_alive_enabled: false,
            active_host_label: missing_host,
            system_metrics: Some(&snapshot),
        })
        .ok_or("expected fallback status bar view")?;
        let fallback_pill = fallback_view
            .system_pill
            .as_ref()
            .ok_or("expected fallback system pill")?;
        assert_eq!(fallback_pill.host_label, None);
        assert_eq!(fallback_pill.label, "CPU 11% · RAM 81% · Disk 89%");
        assert_eq!(fallback_view.plain_text(), "CPU 11% · RAM 81% · Disk 89%");
        assert_eq!(
            fallback_pill.tooltip,
            "Click to open System Monitor (⌘S) · Keep Alive Off"
        );
    }

    Ok(())
}

#[test]
fn status_bar_folder_name_extracts_basename_and_respects_toggle() -> TestResult {
    use owo_mux_core::{
        AuditUrgency, SessionTelemetry, StatusBarAuditPill, StatusBarInput, StatusBarSettings,
        project_status_bar, project_status_bar_folder_name,
    };

    assert_eq!(
        project_status_bar_folder_name(Some("/Volumes/Disk/Workspace/owo-mux"), true).as_deref(),
        Some("owo-mux")
    );
    assert_eq!(
        project_status_bar_folder_name(Some("/Volumes/Disk/Workspace/owo-mux///"), true).as_deref(),
        Some("owo-mux")
    );
    assert_eq!(
        project_status_bar_folder_name(Some("/"), true).as_deref(),
        Some("/")
    );
    assert_eq!(
        project_status_bar_folder_name(Some("///"), true).as_deref(),
        Some("/")
    );
    assert_eq!(
        project_status_bar_folder_name(Some("  ~/dev/my project/  "), true).as_deref(),
        Some("my project")
    );
    assert_eq!(
        project_status_bar_folder_name(Some("/tmp/foo\n\x1bbar"), true).as_deref(),
        Some("foobar")
    );
    assert_eq!(project_status_bar_folder_name(Some("/tmp/\x1b\x07"), true), None);
    assert_eq!(project_status_bar_folder_name(None, true), None);
    assert_eq!(project_status_bar_folder_name(Some(""), true), None);
    assert_eq!(project_status_bar_folder_name(Some("   "), true), None);
    assert_eq!(
        project_status_bar_folder_name(Some("/Volumes/Disk/Workspace/owo-mux"), false),
        None
    );

    let mut view = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings {
            show_context_window: false,
            show_5h_quota: false,
            show_7d_quota: false,
            show_pace: false,
            show_subagents: false,
            ..StatusBarSettings::default()
        },
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 2_000,
        keep_alive_enabled: false,
        active_host_label: Some("Local"),
        system_metrics: None,
    })
    .ok_or("expected visible status bar view")?;
    assert_eq!(view.folder_name, None);

    view.folder_name =
        project_status_bar_folder_name(Some("/Volumes/Disk/Workspace/owo-mux"), true);
    view.audit_pill = Some(StatusBarAuditPill {
        label: "Audit".into(),
        tooltip: "Daily audit due".into(),
        urgency: AuditUrgency::DueSoon,
        days_overdue: Some(1),
        recommended_audit: "clean-slate-audit".into(),
        repo_label: "OwO-Workshop/owo-mux".into(),
        last_audit_date: None,
    });
    assert_eq!(
        view.plain_text(),
        "owo-mux · Audit · Local · CPU -- · RAM -- · Disk --"
    );

    Ok(())
}

#[test]
fn claude_context_window_infers_1m_and_200k_models_and_returns_zero_for_unknown() {
    use owo_mux_core::claude_context_window_for_model;

    assert_eq!(
        claude_context_window_for_model(Some("claude-opus-4-6")),
        1_000_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-sonnet-4-6")),
        1_000_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-opus-4-7-high")),
        1_000_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-sonnet-4-5[1m]")),
        1_000_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-sonnet-4-5-20250929")),
        200_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-opus-4-0")),
        200_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-3-7-sonnet")),
        200_000
    );
    assert_eq!(
        claude_context_window_for_model(Some("claude-haiku-4-5")),
        200_000
    );
    assert_eq!(claude_context_window_for_model(None), 0);
    assert_eq!(claude_context_window_for_model(Some("unknown-model")), 0);
}

#[test]
fn claude_hook_telemetry_tracks_status_line_lifecycle_subagents_and_session_switches() -> TestResult
{
    use owo_mux_core::{
        ClaudeHookTelemetryState, ProgramStatusState, load_claude_hook_telemetry_from_home,
        parse_owo_mux_session_id_env, remove_claude_hook_telemetry_from_home,
        save_claude_hook_telemetry_to_home,
    };

    assert_eq!(parse_owo_mux_session_id_env("42"), Some(42));
    assert_eq!(parse_owo_mux_session_id_env("0"), None);
    assert_eq!(parse_owo_mux_session_id_env("../42"), None);

    let sid_1 = "11111111-1111-4111-8111-111111111111";
    let sid_2 = "22222222-2222-4222-8222-222222222222";
    let mut state = ClaudeHookTelemetryState::default();

    assert!(state.apply_claude_lifecycle_hook_json(
        "SessionStart",
        &format!(r#"{{"session_id":"{sid_1}","transcript_path":"/tmp/{sid_1}.jsonl","source":"startup"}}"#),
        1_000,
    ));
    assert_eq!(state.claude_session_id.as_deref(), Some(sid_1));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Idle)
    );

    assert!(state.apply_claude_lifecycle_hook_json("UserPromptSubmit", "{}", 1_100));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Working)
    );

    assert!(state.apply_claude_lifecycle_hook_json(
        "SubagentStart",
        r#"{"agent_id":"sub-a"}"#,
        1_200,
    ));
    assert!(state.apply_claude_lifecycle_hook_json(
        "SubagentStart",
        r#"{"agent_id":"sub-b"}"#,
        1_250,
    ));
    assert_eq!(state.active_subagents, 2);

    assert!(state.apply_claude_lifecycle_hook_json(
        "SubagentStop",
        r#"{"agent_id":"sub-a"}"#,
        1_300,
    ));
    assert_eq!(state.active_subagents, 1);

    assert!(state.apply_claude_lifecycle_hook_json(
        "Notification",
        r#"{"notification_type":"permission_prompt"}"#,
        1_350,
    ));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Blocked)
    );

    assert!(state.apply_claude_status_line_json(
        &format!(
            r#"{{"session_id":"{sid_1}","transcript_path":"/tmp/{sid_1}.jsonl","model":{{"id":"claude-opus-4-6","display_name":"Opus 4.6"}},"effort":{{"level":"high"}},"context_window":{{"used_percentage":37.4,"context_window_size":1000000,"current_usage":{{"input_tokens":4000,"cache_creation_input_tokens":10000,"cache_read_input_tokens":360000}}}},"rate_limits":{{"five_hour":{{"used_percentage":25.0,"resets_at":1700003600}},"seven_day":{{"used_percentage":40.0,"resets_at":1700500000}}}}}}"#
        ),
        1_400,
    ));
    let ctx = state.context.as_ref().ok_or("expected statusLine context")?;
    assert_eq!(ctx.context_used_percent, 37);
    assert_eq!(ctx.context_percent(), Some(37));
    assert_eq!(ctx.context_tokens, 374_000);
    assert_eq!(ctx.context_window, 1_000_000);
    assert_eq!(ctx.model_label.as_deref(), Some("Claude Opus 4.6"));
    assert_eq!(ctx.effort_label.as_deref(), Some("high"));

    let usage = state
        .to_usage_metrics(1_700_000_000)
        .ok_or("expected usage metrics")?;
    assert_eq!(usage.epoch_secs, 1); // derived from rate_limits_updated_at_ms (1_400 ms), never now_epoch_secs
    assert!((usage.five_hour_percent - 25.0).abs() < 0.01);
    assert!((usage.seven_day_percent - 40.0).abs() < 0.01);

    // statusLine updates advance `seq` without advancing `lifecycle_seq`, preventing stale state replay.
    let prev_lifecycle_seq = state.lifecycle_seq;
    let prev_seq = state.seq;
    assert!(state.apply_claude_status_line_json(
        r#"{"context_window":{"used_percentage":38.0,"context_window_size":1000000}}"#,
        1_450,
    ));
    assert!(state.seq > prev_seq);
    assert_eq!(state.lifecycle_seq, prev_lifecycle_seq);

    // PreToolUse / PostToolUse / Notification variants & SubagentStop underflow safety.
    assert!(state.apply_claude_lifecycle_hook_json("PreToolUse", "{}", 1_460));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Working)
    );
    assert!(state.apply_claude_lifecycle_hook_json("PostToolUse", "{}", 1_465));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Working)
    );
    assert!(state.apply_claude_lifecycle_hook_json(
        "Notification",
        r#"{"notification_type":"auth_success"}"#,
        1_470,
    ));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Working)
    );
    assert!(state.apply_claude_lifecycle_hook_json(
        "Notification",
        r#"{"notification_type":"idle_prompt"}"#,
        1_475,
    ));
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Idle)
    );
    assert!(state.apply_claude_lifecycle_hook_json(
        "SubagentStop",
        r#"{"agent_id":"sub-b"}"#,
        1_480,
    ));
    assert!(state.apply_claude_lifecycle_hook_json(
        "SubagentStop",
        r#"{"agent_id":"unknown"}"#,
        1_485,
    ));
    assert_eq!(state.active_subagents, 0);

    // Locked disk persistence + startup sweep round-trip in private directory.
    let home = std::env::temp_dir().join(format!("owo-mux-claude-hook-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    save_claude_hook_telemetry_to_home(&home, 77, &state)?;
    let loaded = load_claude_hook_telemetry_from_home(&home, 77)
        .ok_or("expected saved claude hook telemetry")?;
    assert_eq!(loaded, state);
    assert!(owo_mux_core::update_claude_hook_telemetry_in_home(&home, 77, |s| {
        s.apply_claude_lifecycle_hook_json("SubagentStart", r#"{"agent_id":"locked-1"}"#, 1_490)
    })?);
    let locked_loaded = load_claude_hook_telemetry_from_home(&home, 77)
        .ok_or("expected locked claude hook telemetry")?;
    assert_eq!(locked_loaded.active_subagents, 1);
    owo_mux_core::clear_claude_hook_telemetry_dir_in_home(&home);
    assert!(load_claude_hook_telemetry_from_home(&home, 77).is_none());

    // Transcript path safety: rejects relative paths, non-.jsonl, and symlinks.
    let real_jsonl = home.join("real.jsonl");
    fs::create_dir_all(&home)?;
    fs::write(
        &real_jsonl,
        r#"{"type":"assistant","message":{"model":"claude-opus-4-6","usage":{"input_tokens":100000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#,
    )?;
    assert_eq!(
        owo_mux_core::load_claude_context_from_transcript_path(&real_jsonl.to_string_lossy())
            .and_then(|c| c.context_percent()),
        Some(10)
    );
    assert!(owo_mux_core::load_claude_context_from_transcript_path("relative.jsonl").is_none());
    let non_jsonl = home.join("notes.txt");
    fs::write(&non_jsonl, "{}")?;
    assert!(
        owo_mux_core::load_claude_context_from_transcript_path(&non_jsonl.to_string_lossy())
            .is_none()
    );
    #[cfg(unix)]
    {
        let link_jsonl = home.join("link.jsonl");
        std::os::unix::fs::symlink(&real_jsonl, &link_jsonl)?;
        assert!(
            owo_mux_core::load_claude_context_from_transcript_path(&link_jsonl.to_string_lossy())
                .is_none()
        );
    }
    remove_claude_hook_telemetry_from_home(&home, 77);
    let _ = fs::remove_dir_all(&home);

    // `/clear` switches session_id and clears stale context & subagents, advancing `context_reset_seq`.
    assert_eq!(state.context_reset_seq, 0);
    assert!(state.apply_claude_lifecycle_hook_json(
        "SessionStart",
        &format!(r#"{{"session_id":"{sid_2}","transcript_path":"/tmp/{sid_2}.jsonl","source":"clear"}}"#),
        1_500,
    ));
    assert_eq!(state.claude_session_id.as_deref(), Some(sid_2));
    assert_eq!(state.active_subagents, 0);
    assert!(state.context.is_none());
    assert_eq!(state.context_reset_seq, 1);

    // `SessionStart` with `source="resume"` also advances `context_reset_seq`.
    assert!(state.apply_claude_lifecycle_hook_json(
        "SessionStart",
        &format!(r#"{{"session_id":"{sid_2}","source":"resume"}}"#),
        1_525,
    ));
    assert_eq!(state.context_reset_seq, 2);

    // Switching `claude_session_id` via `statusLine` advances `context_reset_seq` even without `SessionStart`.
    assert!(state.apply_claude_status_line_json(
        &format!(r#"{{"session_id":"{sid_1}"}}"#),
        1_550,
    ));
    assert_eq!(state.claude_session_id.as_deref(), Some(sid_1));
    assert_eq!(state.context_reset_seq, 3);

    // Legacy JSON without `context_reset_seq` defaults cleanly to `0`.
    let legacy = ClaudeHookTelemetryState::from_json_str(
        r#"{"seq":5,"lifecycle_seq":2,"updated_at_ms":1000,"active_subagents":0}"#,
    )
    .ok_or("expected legacy claude hook telemetry json to parse")?;
    assert_eq!(legacy.context_reset_seq, 0);

    assert!(state.apply_claude_lifecycle_hook_json("Stop", "{}", 1_600));
    assert_eq!(state.context_reset_seq, 3);
    assert_eq!(
        state.lifecycle_program_status_state(),
        Some(ProgramStatusState::Done)
    );
    Ok(())
}

#[test]
fn remote_claude_context_script_passes_tmux_pane_id_and_inspects_ps_tree() {
    use owo_mux_core::{DetectedAgentKind, build_remote_usage_cache_script_for_agent};

    let script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::ClaudeCode,
        Some("/workspace/repo"),
        Some("%19"),
        Some("owo-mux-test"),
        false,
        false,
    );
    assert!(script.contains("===CLAUDE_CONTEXT==="));
    assert!(script.contains("'%19'"));
    assert!(script.contains("'owo-mux-test'"));
    assert!(script.contains("--session-id"));
    assert!(script.contains("ps"));
}

#[test]
fn codex_rollout_handles_baseline_tokens_compaction_large_head_and_widened_tail() -> TestResult {
    use owo_mux_core::{load_codex_session_telemetry_from_home, parse_codex_rollout_tail};

    // Baseline tokens: <= 12_000 reports 0% used when window > 12_000.
    let fresh_jsonl = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":11500},"model_context_window":258400}}}"#;
    let fresh = parse_codex_rollout_tail(fresh_jsonl)
        .and_then(|t| t.context)
        .ok_or("expected fresh codex context")?;
    assert_eq!(fresh.context_used_percent, 0);

    // context_compacted after the last token_count invalidates stale pre-compaction tokens but preserves rate_limits.
    let compacted_jsonl = concat!(
        r#"{"type":"turn_context","payload":{"model":"gpt-5.4","effort":"high"}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":220000},"model_context_window":258400},"rate_limits":{"primary":{"used_percent":40.0,"resets_at":2099000000}}}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"context_compacted"}}"#,
        "\n",
    );
    let after_compact =
        parse_codex_rollout_tail(compacted_jsonl).ok_or("expected rate_limits after compaction")?;
    assert!(
        after_compact.context.is_none(),
        "pre-compaction last_token_usage must be treated as stale"
    );
    assert!(after_compact.primary_rate_limit.is_some());

    // A newer token_count after context_compacted is accepted normally.
    let post_compact_jsonl = format!(
        "{compacted_jsonl}{}",
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":36640},"model_context_window":258400}}}"#
    );
    let post_compact = parse_codex_rollout_tail(&post_compact_jsonl)
        .and_then(|t| t.context)
        .ok_or("expected post-compaction context")?;
    assert_eq!(post_compact.context_tokens, 36_640);
    // (36_640 - 12_000) / (258_400 - 12_000) = 10.0%
    assert_eq!(post_compact.context_used_percent, 10);

    // Large session_meta (> 4 KiB base_instructions) + large function_call_output (> 64 KiB) still resolve.
    let root = std::env::temp_dir().join(format!(
        "owo-mux-codex-large-scan-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("workspace/large");
    let sessions_dir = root.join(".codex/sessions/2026/12/07");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&sessions_dir)?;
    let big_instructions = "x".repeat(12_000);
    let big_tool_output = "y".repeat(90_000);
    let rollout_path = sessions_dir.join("rollout-2026-12-07T10-00-00-0194b1a2-3c4d-7e5f-8a9b-0c1d2e3f4a5b.jsonl");
    fs::write(
        &rollout_path,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"0194b1a2-3c4d-7e5f-8a9b-0c1d2e3f4a5b\",\"base_instructions\":\"{big_instructions}\",\"cwd\":{},\"model\":\"gpt-5.4\",\"effort\":\"\",\"collaboration_mode\":{{\"settings\":{{\"reasoning_effort\":\"medium\"}}}}}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":61280,\"cached_input_tokens\":40000,\"output_tokens\":0}},\"model_context_window\":258400}}}}}}\n\
{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"output\":\"{big_tool_output}\"}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":null,\"rate_limits\":{{\"primary\":{{\"used_percent\":14.0,\"resets_at\":2099000000}}}}}}}}\n",
            JsonValue::String(repo_dir.to_string_lossy().into_owned()).to_json_string()
        ),
    )?;

    let loaded = load_codex_session_telemetry_from_home(&root, &repo_dir.to_string_lossy())
        .ok_or("expected codex session with >4 KiB head and >64 KiB tool output to load")?;
    let ctx = loaded.context.as_ref().ok_or("expected loaded context")?;
    assert_eq!(ctx.context_tokens, 61_280);
    // (61_280 - 12_000) / (258_400 - 12_000) = 20.0%
    assert_eq!(ctx.context_used_percent, 20);
    assert_eq!(ctx.model_label.as_deref(), Some("GPT 5.4"));
    assert_eq!(ctx.effort_label.as_deref(), Some("medium"));
    assert!(loaded.primary_rate_limit.is_some());

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn remote_codex_script_tracks_mid_session_model_effort_reasoning_fallback_and_compaction()
-> TestResult {
    use std::process::Command;

    use owo_mux_core::{
        DetectedAgentKind, build_remote_usage_cache_script_for_agent,
        parse_collected_usage_and_context_output,
    };

    let root = std::env::temp_dir().join(format!(
        "owo-mux-remote-codex-override-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("repo");
    let codex_dir = root.join(".codex/sessions/2026/12/07");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&codex_dir)?;
    let repo_str = repo_dir.to_string_lossy().into_owned();

    fs::write(
        codex_dir.join("rollout-2026-12-07T11-00-00-override.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":{},\"model\":\"gpt-5.3-codex\",\"effort\":\"low\"}}}}\n\
{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-5.4\",\"collaboration_mode\":{{\"settings\":{{\"reasoning_effort\":\"xhigh\"}}}}}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":61280,\"cached_input_tokens\":30000,\"total_tokens\":61280}},\"model_context_window\":258400}},\"rate_limits\":{{\"primary\":{{\"used_percent\":12.0,\"resets_at\":2099000000}}}}}}}}\n",
            JsonValue::String(repo_str.clone()).to_json_string()
        ),
    )?;

    let script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::Codex,
        Some(&repo_str),
        None,
        None,
        true,
        false,
    );
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .env("HOME", &root)
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    assert!(output.status.success(), "sh failed: {:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let parsed = parse_collected_usage_and_context_output(&stdout, 1_796_350_000);
    let tel = parsed
        .codex_telemetry
        .ok_or("expected remote codex telemetry")?;
    let ctx = tel.context.as_ref().ok_or("expected remote codex context")?;
    assert_eq!(ctx.raw_model.as_deref(), Some("gpt-5.4"));
    assert_eq!(ctx.model_label.as_deref(), Some("GPT 5.4"));
    assert_eq!(ctx.effort_label.as_deref(), Some("xhigh"));
    assert_eq!(ctx.context_used_percent, 20);

    // Appending context_compacted invalidates stale pre-compaction context while preserving rate_limits.
    let rollout_file = codex_dir.join("rollout-2026-12-07T11-00-00-override.jsonl");
    let mut compacted_content = fs::read_to_string(&rollout_file)?;
    compacted_content
        .push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"context_compacted\"}}\n");
    fs::write(&rollout_file, compacted_content)?;
    let compacted_out = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .env("HOME", &root)
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    assert!(compacted_out.status.success());
    let compacted_stdout = String::from_utf8_lossy(&compacted_out.stdout).into_owned();
    let compacted_parsed =
        parse_collected_usage_and_context_output(&compacted_stdout, 1_796_350_000);
    let compacted_tel = compacted_parsed
        .codex_telemetry
        .ok_or("expected remote codex telemetry after compaction")?;
    assert!(
        compacted_tel.context.is_none(),
        "remote context_compacted must clear stale pre-compaction tokens"
    );
    assert!(compacted_tel.primary_rate_limit.is_some());

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn codex_per_pane_binding_extracts_resume_uuid_lsof_fd_and_isolates_parallel_panes() -> TestResult {
    use owo_mux_core::{
        collect_codex_ps_tree_pids, extract_codex_rollout_path_from_lsof,
        extract_codex_session_id_from_ps_tree,
        load_codex_session_telemetry_from_home_with_session,
        load_codex_session_telemetry_from_rollout_path,
    };

    let sid_a = "0194b1a2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";
    let sid_b = "0194b1a2-3c4d-7e5f-8a9b-ffffffffffff";
    let ps_output = format!(
        "  100    1 -zsh\n\
  101  100 /opt/homebrew/bin/codex resume --full-auto {sid_a}\n\
  102  101 /bin/sh -c git commit -m 'codex resume {sid_b}'\n\
  200    1 -zsh\n\
  201  200 node /usr/local/bin/codex resume {sid_b}\n\
  300    1 -zsh\n\
  301  300 codex exec \"resume {sid_b}\"\n"
    );
    assert_eq!(
        extract_codex_session_id_from_ps_tree(&ps_output, 100).as_deref(),
        Some(sid_a)
    );
    assert_eq!(
        extract_codex_session_id_from_ps_tree(&ps_output, 200).as_deref(),
        Some(sid_b)
    );
    assert_eq!(
        extract_codex_session_id_from_ps_tree(&ps_output, 300),
        None,
        "resume inside another subcommand or prompt must not bind"
    );
    assert_eq!(collect_codex_ps_tree_pids(&ps_output, 100), vec![101]);

    let lsof_out = format!(
        "p101\nf3\nn/dev/ttys001\nf12\nn/Users/me/.codex/sessions/2026/12/07/rollout-2026-12-07T10-00-00-{sid_a}.jsonl\n"
    );
    assert_eq!(
        extract_codex_rollout_path_from_lsof(&lsof_out),
        Some(std::path::PathBuf::from(format!(
            "/Users/me/.codex/sessions/2026/12/07/rollout-2026-12-07T10-00-00-{sid_a}.jsonl"
        )))
    );

    let root = std::env::temp_dir().join(format!(
        "owo-mux-codex-per-pane-binding-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("workspace/shared");
    let sessions_dir = root.join(".codex/sessions/2026/12/07");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&sessions_dir)?;
    let cwd_json = JsonValue::String(repo_dir.to_string_lossy().into_owned()).to_json_string();
    let rollout_a = sessions_dir.join(format!("rollout-2026-12-07T09-00-00-{sid_a}.jsonl"));
    let rollout_b = sessions_dir.join(format!("rollout-2026-12-07T10-00-00-{sid_b}.jsonl"));
    fs::write(
        &rollout_a,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{sid_a}\",\"cwd\":{cwd_json},\"model\":\"o3\"}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"total_tokens\":30000}},\"model_context_window\":200000}}}}}}\n"
        ),
    )?;
    fs::write(
        &rollout_b,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{sid_b}\",\"cwd\":{cwd_json},\"model\":\"gpt-5.4\"}}}}\n\
{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"total_tokens\":90000}},\"model_context_window\":200000}}}}}}\n"
        ),
    )?;

    // Direct FD binding reads rollout_a even if rollout_b is newer.
    let direct_a = load_codex_session_telemetry_from_rollout_path(&rollout_a)
        .and_then(|t| t.context)
        .ok_or("expected direct rollout_a")?;
    assert_eq!(direct_a.context_tokens, 30_000);

    // Explicit resume UUID binding selects rollout_a despite shared cwd.
    let by_sid_a = load_codex_session_telemetry_from_home_with_session(
        &root,
        &repo_dir.to_string_lossy(),
        Some(sid_a),
    )
    .and_then(|t| t.context)
    .ok_or("expected rollout_a by session id")?;
    assert_eq!(by_sid_a.context_tokens, 30_000);

    let by_sid_b = load_codex_session_telemetry_from_home_with_session(
        &root,
        &repo_dir.to_string_lossy(),
        Some(sid_b),
    )
    .and_then(|t| t.context)
    .ok_or("expected rollout_b by session id")?;
    assert_eq!(by_sid_b.context_tokens, 90_000);

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn grok_model_windows_session_parser_remote_probe_and_status_bar_projection() -> TestResult {
    use owo_mux_core::{
        DetectedAgentKind, QuotaProvider, SessionTelemetry, StatusBarInput, StatusBarSettings,
        UsageCacheState, build_remote_usage_cache_script_for_agent, grok_context_window_for_model,
        load_grok_session_context_from_home, parse_collected_usage_and_context_output,
        parse_grok_session_files, project_status_bar_for_agent, quota_provider_for_agent,
    };

    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Grok),
        QuotaProvider::None
    );

    assert_eq!(grok_context_window_for_model(Some("grok-4.3")), 1_000_000);
    assert_eq!(grok_context_window_for_model(Some("grok-4.20")), 1_000_000);
    assert_eq!(grok_context_window_for_model(Some("grok-4.5")), 500_000);
    assert_eq!(grok_context_window_for_model(Some("grok-4.6")), 500_000);
    assert_eq!(grok_context_window_for_model(Some("grok-4.7")), 500_000);
    assert_eq!(
        grok_context_window_for_model(Some("grok-build-0.1")),
        256_000
    );
    assert_eq!(grok_context_window_for_model(Some("grok-4.30")), 0);
    assert_eq!(grok_context_window_for_model(Some("grok-unknown")), 0);
    assert_eq!(grok_context_window_for_model(None), 0);

    let summary_json = r#"{"current_model_id":"grok-4.3","updated_at":"2026-12-07T12:00:00Z"}"#;
    let updates_jsonl = "\
{\"sessionUpdate\":\"message_chunk\",\"text\":\"hello\"}\n\
{\"sessionUpdate\":\"turn_completed\",\"usage\":{\"promptTokens\":180000,\"completionTokens\":2400,\"totalTokens\":182400,\"cacheReadTokens\":50000,\"cacheWriteTokens\":10000}}\n";
    let parsed = parse_grok_session_files(Some(summary_json), updates_jsonl)
        .ok_or("expected parsed grok session")?;
    assert_eq!(parsed.context_tokens, 180_000);
    assert_eq!(parsed.context_window, 1_000_000);
    assert_eq!(parsed.context_percent(), Some(18));
    assert_eq!(parsed.model_label.as_deref(), Some("Grok 4.3"));
    assert_eq!(parsed.raw_model.as_deref(), Some("grok-4.3"));

    // Nested ACP params.update shape with explicit turn model overrides summary model.
    let nested_updates = r#"{"params":{"update":{"sessionUpdate":"turn_completed","model":"grok-4.5","usage":{"promptTokens":125000,"totalTokens":130000}}}}"#;
    let parsed_nested = parse_grok_session_files(Some(summary_json), nested_updates)
        .ok_or("expected nested grok session")?;
    assert_eq!(parsed_nested.context_window, 500_000);
    assert_eq!(parsed_nested.context_percent(), Some(25));
    assert_eq!(parsed_nested.model_label.as_deref(), Some("Grok 4.5"));

    // Local directory loader with URL-encoded cwd under custom GROK_HOME.
    let root = std::env::temp_dir().join(format!(
        "owo-mux-grok-session-loader-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let repo_dir = root.join("work/my-repo");
    fs::create_dir_all(&repo_dir)?;
    let encoded_cwd = repo_dir
        .to_string_lossy()
        .replace('/', "%2F");
    let grok_home = root.join("custom-grok-home");
    let session_dir = grok_home
        .join("sessions")
        .join(&encoded_cwd)
        .join("11111111-2222-4333-8444-555555555555");
    fs::create_dir_all(&session_dir)?;
    fs::write(session_dir.join("summary.json"), summary_json)?;
    fs::write(session_dir.join("updates.jsonl"), updates_jsonl)?;

    let loaded = load_grok_session_context_from_home(
        &root,
        Some(&grok_home.to_string_lossy()),
        &repo_dir.to_string_lossy(),
    )
    .ok_or("expected loaded grok session")?;
    assert_eq!(loaded.context_tokens, 180_000);
    assert_eq!(loaded.context_percent(), Some(18));
    assert_eq!(loaded.model_label.as_deref(), Some("Grok 4.3"));

    // Remote SSH script & parser for ===GROK_CONTEXT===.
    let script = build_remote_usage_cache_script_for_agent(
        DetectedAgentKind::Grok,
        Some("/Users/example/repo"),
        None,
        None,
        true,
        false,
    );
    assert!(script.contains("===GROK_CONTEXT==="));
    assert!(!script.contains("===USAGE==="));
    let remote_out = "===EPOCH===\n1700000000\n===GROK_CONTEXT===\n{\"current_model_id\":\"grok-4.20\",\"turn\":{\"sessionUpdate\":\"turn_completed\",\"usage\":{\"promptTokens\":300000,\"totalTokens\":305000}}}\n";
    let remote_parsed = parse_collected_usage_and_context_output(remote_out, 1);
    let remote_ctx = remote_parsed
        .grok_context
        .ok_or("expected remote grok_context")?;
    assert_eq!(remote_ctx.context_percent(), Some(30));
    assert_eq!(remote_ctx.context_tokens, 300_000);
    assert_eq!(remote_ctx.model_label.as_deref(), Some("Grok 4.20"));

    // Status bar projection: full telemetry, tokens-only, and empty (omits ctx -- and plan quota).
    let settings = StatusBarSettings::default();
    let fresh_usage = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 22.0,
        five_hour_reset: "3h".into(),
        seven_day_percent: 45.0,
        seven_day_reset: "5d".into(),
        pace_percent: 4,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });
    let grok_full = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Grok 4.3".into()),
                context_used_percent: Some(18),
                context_tokens: Some(180_000),
                active_subagents: Some(2),
                ..SessionTelemetry::default()
            },
            usage: &fresh_usage,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Grok,
        None,
        Some("Gem"),
    )
    .ok_or("expected grok status bar view")?;
    assert_eq!(
        grok_full.plain_text(),
        "Grok 4.3 · ctx 18% 180k · ⚡ 2 · CPU -- · RAM -- · Disk --"
    );

    let grok_tokens_only = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Grok Future".into()),
                context_tokens: Some(42_000),
                ..SessionTelemetry::default()
            },
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Grok,
        None,
        None,
    )
    .ok_or("expected grok tokens-only view")?;
    assert_eq!(
        grok_tokens_only.plain_text(),
        "Grok Future · ctx 42k · CPU -- · RAM -- · Disk --"
    );

    let grok_no_ctx = project_status_bar_for_agent(
        &StatusBarInput {
            settings,
            telemetry: SessionTelemetry {
                model_label: Some("Grok 4.3".into()),
                ..SessionTelemetry::default()
            },
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Grok,
        None,
        None,
    )
    .ok_or("expected grok view without placeholder")?;
    assert_eq!(
        grok_no_ctx.plain_text(),
        "Grok 4.3 · CPU -- · RAM -- · Disk --",
        "Grok must omit ctx -- and plan n/a placeholders when unavailable"
    );

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn big_five_quota_provider_and_kimi_status_bar_projection() -> Result<(), Box<dyn std::error::Error>>
{
    use owo_mux_core::{
        BIG_FIVE_HARNESSES, DetectedAgentKind, QuotaProvider, SessionTelemetry, StatusBarInput,
        StatusBarSettings, UsageCacheState, project_status_bar_for_agent, quota_provider_for_agent,
    };

    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::ClaudeCode),
        QuotaProvider::Claude
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::GeminiAntigravity),
        QuotaProvider::Antigravity
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Codex),
        QuotaProvider::Codex
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Grok),
        QuotaProvider::None
    );
    assert_eq!(
        quota_provider_for_agent(DetectedAgentKind::Kimi),
        QuotaProvider::None
    );

    for harness in BIG_FIVE_HARNESSES {
        let profile = harness.harness_profile();
        let has_provider = quota_provider_for_agent(harness) != QuotaProvider::None;
        assert_eq!(
            profile.supports_quota_pace, has_provider,
            "HarnessProfile::supports_quota_pace must match quota_provider_for_agent for {harness:?}"
        );
    }

    let kimi_view = project_status_bar_for_agent(
        &StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry {
                model_label: Some("Kimi K2".into()),
                context_used_percent: Some(31),
                ..SessionTelemetry::default()
            },
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_010,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::Kimi,
        None,
        None,
    )
    .ok_or("expected kimi status bar view")?;
    assert_eq!(
        kimi_view.plain_text(),
        "Kimi K2 · ctx 31% · CPU -- · RAM -- · Disk --",
        "Kimi must render model + ctx% without Claude/Codex plan quota placeholders"
    );

    Ok(())
}

#[test]
fn parse_usage_tsv_accepts_blank_5h_with_valid_7d_and_reflexive_eq() -> TestResult {
    use owo_mux_core::{
        DetectedAgentKind, QuotaWindowState, SessionTelemetry, StatusBarInput, StatusBarSettings,
        project_status_bar_for_agent,
    };
    let parsed = parse_usage_tsv("1796437887\t\t\t11\t5d12h\t10\n")
        .ok_or("expected valid parse for blank 5h with valid 7d")?;
    assert_eq!(parsed.epoch_secs, 1_796_437_887);
    assert!(parsed.five_hour_unavailable);
    assert!(!parsed.five_hour_disabled);
    assert!(parsed.five_hour_percent.is_finite());
    assert_eq!(
        parsed.five_hour_window_state(),
        QuotaWindowState::Unavailable
    );
    assert_eq!(parsed.seven_day_percent, 11.0);
    assert_eq!(parsed.seven_day_reset, "5d12h");
    assert_eq!(parsed.pace_percent, 10);
    assert_eq!(parsed, parsed.clone(), "PartialEq must remain reflexive");

    let view = project_status_bar_for_agent(
        &StatusBarInput {
            settings: StatusBarSettings {
                show_system_summary: false,
                show_context_window: false,
                ..StatusBarSettings::default()
            },
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Available(parsed),
            now_epoch_secs: 1_796_437_900,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        },
        DetectedAgentKind::ClaudeCode,
        None,
        None,
    )
    .ok_or("expected Claude status bar view")?;
    assert_eq!(view.plain_text(), "5h -- · 7d 11% (5d) · pace +10%");

    let remote_script =
        owo_mux_core::build_remote_usage_cache_script_with_options(None, true);
    assert!(
        remote_script.contains("($2 != \"\" || $4 != \"\")"),
        "remote awk guard must allow blank 5h when 7d is present"
    );
    assert!(
        remote_script.contains("cache/usage.toml"),
        "remote usage script must check usage.toml before usage.txt"
    );
    Ok(())
}

#[test]
fn usage_toml_per_agent_parsing_isolation_and_usage_txt_fallback() -> TestResult {
    use owo_mux_core::{QuotaProvider, QuotaWindowState};
    let full_toml = r#"
[claude]
epoch_secs = 1796437887
five_hour_percent = 24.5
five_hour_reset = "2h15m"
seven_day_percent = 11.0
seven_day_reset = "5d12h"
pace_percent = 10

[codex]
epoch_secs = 1796437999
five_hour_percent = 77.0
five_hour_reset = "45m"
seven_day_percent = 65.0
seven_day_reset = "2d3h"
pace_percent = -12

[agy]
epoch_secs = 1796438000
seven_day_percent = 30.0
seven_day_reset = "4d1h"
pace_percent = 4
"#;
    assert_eq!(
        usage_toml_section_for_provider(QuotaProvider::Claude),
        Some("claude")
    );
    assert_eq!(
        usage_toml_section_for_provider(QuotaProvider::Codex),
        Some("codex")
    );
    assert_eq!(
        usage_toml_section_for_provider(QuotaProvider::Antigravity),
        Some("agy")
    );
    assert_eq!(usage_toml_section_for_provider(QuotaProvider::None), None);

    let claude = parse_usage_toml_section(full_toml, "claude")
        .ok_or("expected [claude] section to parse")?;
    assert_eq!(claude.epoch_secs, 1_796_437_887);
    assert_eq!(claude.five_hour_window_state(), QuotaWindowState::Active(25));
    assert_eq!(claude.five_hour_reset, "2h15m");
    assert_eq!(claude.seven_day_percent, 11.0);
    assert_eq!(claude.seven_day_reset, "5d12h");
    assert_eq!(claude.pace_percent, 10);

    let codex = parse_usage_toml_section(full_toml, "codex")
        .ok_or("expected [codex] section to parse")?;
    assert_eq!(codex.five_hour_percent, 77.0);
    assert_eq!(codex.pace_percent, -12);

    let agy = parse_usage_toml_section(full_toml, "agy")
        .ok_or("expected [agy] section without 5h to parse")?;
    assert!(agy.five_hour_unavailable);
    assert_eq!(agy.five_hour_window_state(), QuotaWindowState::Unavailable);
    assert_eq!(agy, agy.clone());

    assert!(
        parse_usage_toml_section(full_toml, "gemini").is_none(),
        "missing [gemini] section must not bleed from other sections"
    );

    let blank_5h_claude = r#"
[claude]
epoch_secs = 1796437887
seven_day_percent = 11
seven_day_reset = "5d12h"
pace_percent = 10
"#;
    let parsed_blank = parse_usage_toml_section(blank_5h_claude, "claude")
        .ok_or("expected [claude] with omitted 5h to parse")?;
    assert!(parsed_blank.five_hour_unavailable);
    assert_eq!(
        parsed_blank.five_hour_window_state(),
        QuotaWindowState::Unavailable
    );
    assert_eq!(parsed_blank, parsed_blank.clone());

    let tmp_dir = std::env::temp_dir().join(format!(
        "owo-mux-usage-toml-fallback-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    let cache_dir = tmp_dir.join("context/cache");
    fs::create_dir_all(&cache_dir)?;

    // Only usage.txt present -> graceful fallback works.
    fs::write(cache_dir.join("usage.txt"), "1796437887\t\t\t11\t5d12h\t10\n")?;
    let from_txt = load_usage_cache_from_home(&tmp_dir);
    assert_eq!(from_txt, UsageCacheState::Available(parsed_blank.clone()));

    // usage.toml with only [codex] -> still falls back to usage.txt for Claude without bleeding.
    fs::write(
        cache_dir.join("usage.toml"),
        "[codex]\nepoch_secs = 9999\nseven_day_percent = 99\n",
    )?;
    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Available(parsed_blank)
    );

    // usage.toml with [claude] -> preferred over usage.txt.
    fs::write(cache_dir.join("usage.toml"), full_toml)?;
    assert_eq!(
        load_usage_cache_from_home(&tmp_dir),
        UsageCacheState::Available(claude.clone())
    );

    // Remote ===USAGE=== parser also parses TOML [claude].
    let remote_out = format!("===EPOCH===\n1796437900\n===USAGE===\n{full_toml}");
    let (remote_state, _) = owo_mux_core::parse_collected_usage_output(&remote_out, 1_796_437_900);
    assert_eq!(remote_state, UsageCacheState::Available(claude));

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}

#[test]
fn agy_and_claude_transcript_step_up_tail_past_64kib_trailing_entry() -> TestResult {
    let tmp_dir = std::env::temp_dir().join(format!(
        "owo-mux-transcript-step-tail-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);

    let big_padding = "x".repeat(90_000);

    // 1. agy transcript with >64 KiB trailing line after usage turn.
    let agy_cid = "11111111-2222-3333-4444-555555555555";
    let agy_log = tmp_dir
        .join(".gemini/antigravity-cli/brain")
        .join(agy_cid)
        .join(".system_generated/logs/transcript.jsonl");
    if let Some(parent) = agy_log.parent() {
        fs::create_dir_all(parent)?;
    }
    let agy_content = format!(
        "{{\"input_tokens\":120000,\"cache_read_tokens\":30000,\"model\":\"claude-opus-4-6-high\"}}\n{{\"tool_result\":\"{big_padding}\"}}\n"
    );
    fs::write(&agy_log, agy_content)?;
    let agy_ctx = owo_mux_core::load_agy_session_context_for_conversation_from_home(
        &tmp_dir, agy_cid,
    )
    .ok_or("expected stepped tail to find agy usage before >64 KiB trailing entry")?;
    assert_eq!(agy_ctx.context_tokens, 150_000);
    assert_eq!(agy_ctx.context_used_percent, 15);

    // 2. claude transcript with >64 KiB trailing line after assistant usage entry.
    let claude_sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let fake_cwd = tmp_dir.join("workspace/demo");
    fs::create_dir_all(&fake_cwd)?;
    let cwd_str = fake_cwd.to_str().ok_or("non-utf8 cwd")?;
    let encoded_cwd: String = cwd_str
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let claude_log = tmp_dir
        .join(".claude/projects")
        .join(encoded_cwd)
        .join(format!("{claude_sid}.jsonl"));
    if let Some(parent) = claude_log.parent() {
        fs::create_dir_all(parent)?;
    }
    let claude_content = format!(
        "{{\"type\":\"assistant\",\"message\":{{\"model\":\"claude-opus-4-6\",\"usage\":{{\"input_tokens\":45000,\"cache_creation_input_tokens\":5000,\"cache_read_input_tokens\":50000}}}}}}\n{{\"type\":\"user\",\"content\":\"{big_padding}\"}}\n"
    );
    fs::write(&claude_log, claude_content)?;

    let claude_log_str = claude_log.to_str().ok_or("non-utf8 claude log path")?;
    let by_path = owo_mux_core::load_claude_context_from_transcript_path(claude_log_str)
        .ok_or("expected load_claude_context_from_transcript_path to step past >64 KiB tail")?;
    assert_eq!(by_path.context_tokens, 100_000);

    let by_home_bound =
        owo_mux_core::load_claude_session_context_from_home(&tmp_dir, cwd_str, Some(claude_sid))
            .ok_or("expected bound load_claude_session_context_from_home to step past >64 KiB tail")?;
    assert_eq!(by_home_bound.context_tokens, 100_000);

    let by_home_unbound =
        owo_mux_core::load_claude_session_context_from_home(&tmp_dir, cwd_str, None)
            .ok_or("expected unbound load_claude_session_context_from_home to step past >64 KiB tail")?;
    assert_eq!(by_home_unbound.context_tokens, 100_000);

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}
