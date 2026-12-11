use std::collections::{BTreeMap, HashSet};
use std::fs;

use owo_mux_core::{
    CapabilityTier, ControlCommand, ControlServer, JsonValue, OWO_QUICK_OPEN_TOOLS,
    OwoSuitesConfig, SimControlServer, SuiteSessionSlug, build_ability_manifest_json,
    builtin_suites, load_suites_config_from_config_dir, parse_suites_config_toml,
};

#[test]
fn quick_open_tools_covers_all_ten_canonical_owo_products() {
    assert_eq!(OWO_QUICK_OPEN_TOOLS.len(), 10);
    let slugs: HashSet<&str> = OWO_QUICK_OPEN_TOOLS.iter().map(|t| t.slug).collect();
    for expected in [
        "control", "speak", "hardware", "macros", "maker", "print", "engine", "pixel", "room",
        "harness",
    ] {
        assert!(
            slugs.contains(expected),
            "missing canonical OwO product `{expected}` in OWO_QUICK_OPEN_TOOLS"
        );
    }
    for tool in OWO_QUICK_OPEN_TOOLS {
        assert!(
            tool.label.starts_with("OwO "),
            "expected `OwO <Tool>` label, got `{}`",
            tool.label
        );
    }
}

#[test]
fn builtin_suites_match_ecosystem_spec() {
    let suites = builtin_suites();
    assert_eq!(suites.len(), 3);

    assert_eq!(suites[0].slug, "game");
    assert_eq!(suites[0].label, "Game Studio");
    assert_eq!(suites[0].folder_name, "Game Studio");
    assert_eq!(
        suites[0].sessions,
        vec![
            SuiteSessionSlug::Terminal,
            SuiteSessionSlug::Pixel,
            SuiteSessionSlug::Engine
        ]
    );

    assert_eq!(suites[1].slug, "hardware");
    assert_eq!(suites[1].label, "Hardware Lab");
    assert_eq!(suites[1].folder_name, "Hardware Lab");
    assert_eq!(
        suites[1].sessions,
        vec![
            SuiteSessionSlug::Terminal,
            SuiteSessionSlug::Hardware,
            SuiteSessionSlug::Maker,
            SuiteSessionSlug::Print
        ]
    );

    assert_eq!(suites[2].slug, "print");
    assert_eq!(suites[2].label, "Print Station");
    assert_eq!(suites[2].folder_name, "Print Station");
    assert_eq!(
        suites[2].sessions,
        vec![SuiteSessionSlug::Terminal, SuiteSessionSlug::Print]
    );
}

#[test]
fn parses_user_defined_suites_and_builtin_overrides_from_owo_toml()
-> Result<(), Box<dyn std::error::Error>> {
    let parsed = parse_suites_config_toml(
        r#"
[defaults]
lazy_start_coupled_driver = true

[suites.game]
label = "Indie Studio"
folder_name = "My Game"
workspace = "/Volumes/Tabletop/Games/demo"
sessions = ["terminal", "pixel", "engine", "monitor"]

[suites.robotics]
label = "Robotics Bench"
sessions = ["terminal", "hardware", "maker"]
workspace = "/Volumes/Tabletop/Office/robotics"
"#,
    )?;

    assert_eq!(parsed.suites.len(), 4);
    let game = parsed.resolve("game").ok_or("missing game suite")?;
    assert_eq!(game.label, "Indie Studio");
    assert_eq!(game.folder_name, "My Game");
    assert_eq!(game.workspace.as_deref(), Some("/Volumes/Tabletop/Games/demo"));
    assert_eq!(game.sessions.len(), 4);

    let robotics = parsed.resolve("robotics").ok_or("missing robotics suite")?;
    assert_eq!(robotics.label, "Robotics Bench");
    assert_eq!(robotics.folder_name, "Robotics Bench");
    assert!(!robotics.is_builtin);
    assert_eq!(
        robotics.sessions,
        vec![
            SuiteSessionSlug::Terminal,
            SuiteSessionSlug::Hardware,
            SuiteSessionSlug::Maker
        ]
    );

    assert_eq!(
        parsed.resolve("Print Station").map(|s| s.slug.as_str()),
        Some("print")
    );
    Ok(())
}

#[test]
fn rejects_invalid_suite_configs_and_degrades_safely_on_dir_load()
-> Result<(), Box<dyn std::error::Error>> {
    for bad in [
        "[suites.BadUpper]\nsessions = [\"terminal\"]\n",
        "[suites.empty]\nsessions = []\n",
        "[suites.missing_sessions]\nlabel = \"No Sessions\"\n",
        "[suites.unknown_tool]\nsessions = [\"terminal\", \"bogus\"]\n",
        "[suites.traversal]\nsessions = [\"terminal\"]\nworkspace = \"/tmp/../etc\"\n",
    ] {
        assert!(
            parse_suites_config_toml(bad).is_err(),
            "expected error for invalid suite config:\n{bad}"
        );
    }

    let tmp_dir = std::env::temp_dir().join(format!("owo-mux-suites-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;

    let (default_cfg, err) = load_suites_config_from_config_dir(&tmp_dir);
    assert!(err.is_none());
    assert_eq!(default_cfg, OwoSuitesConfig::default());

    fs::write(
        tmp_dir.join("owo.toml"),
        "[suites.custom]\nlabel = \"Custom Lab\"\nsessions = [\"terminal\", \"control\"]\n",
    )?;
    let (loaded_cfg, load_err) = load_suites_config_from_config_dir(&tmp_dir);
    assert!(load_err.is_none());
    assert!(loaded_cfg.resolve("custom").is_some());

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}

#[test]
fn open_suite_rpc_creates_folder_binds_workspace_and_binds_folder_driver_without_spawning_helpers()
-> Result<(), Box<dyn std::error::Error>> {
    let manifest = build_ability_manifest_json();
    let commands = manifest
        .as_object()
        .and_then(|obj| obj.get("commands"))
        .and_then(JsonValue::as_array)
        .ok_or("missing commands array in ability manifest")?;
    assert!(
        commands
            .iter()
            .any(|cmd| cmd.as_object().and_then(|o| o.get("name")).and_then(JsonValue::as_str) == Some("mux.open_suite")),
        "AbilityManifest must advertise mux.open_suite"
    );

    let mut args = BTreeMap::new();
    args.insert("suite".into(), JsonValue::String("game".into()));
    args.insert(
        "workspace".into(),
        JsonValue::String("/Volumes/Tabletop/Games/demo".into()),
    );
    let cmd = ControlCommand::from_tool_call("open_suite", &JsonValue::Object(args))?;
    assert_eq!(cmd.tier(), CapabilityTier::Orchestrate);
    assert_eq!(cmd.tool_name(), "open_suite");

    let mut server = SimControlServer::new_with_local_session()?;
    let result = server.execute(cmd)?;
    let obj = result.as_object().ok_or("expected JSON object result")?;
    assert_eq!(obj.get("suite").and_then(JsonValue::as_str), Some("game"));
    assert_eq!(
        obj.get("folder").and_then(JsonValue::as_str),
        Some("Game Studio")
    );
    assert_eq!(
        obj.get("workspace").and_then(JsonValue::as_str),
        Some("/Volumes/Tabletop/Games/demo")
    );
    let session_ids = obj
        .get("session_ids")
        .and_then(JsonValue::as_array)
        .ok_or("missing session_ids")?;
    assert_eq!(session_ids.len(), 3);
    let created_ids = obj
        .get("created_session_ids")
        .and_then(JsonValue::as_array)
        .ok_or("missing created_session_ids")?;
    assert_eq!(created_ids.len(), 3);

    let driver_id_raw = obj
        .get("driver_session_id")
        .and_then(JsonValue::as_i64)
        .ok_or("missing driver_session_id")?;

    let controller = server.runtime().controller();
    assert_eq!(
        controller
            .sessions()
            .iter()
            .filter(|s| s.is_helper)
            .count(),
        0,
        "opening a suite must not eagerly spawn hidden coupled helper PTYs"
    );
    assert_eq!(
        controller.helper_session_id().map(|id| id.raw() as i64),
        Some(driver_id_raw),
        "active Browser session in suite folder must bind to the folder's existing Driver Terminal"
    );
    for raw_id in session_ids {
        let id_num = raw_id.as_i64().ok_or("session_id must be integer")? as u64;
        let session = controller
            .session(owo_mux_core::SessionId::new(id_num))
            .ok_or("missing suite session")?;
        assert_eq!(
            session.working_directory.as_deref(),
            Some("/Volumes/Tabletop/Games/demo")
        );
    }

    let repeat_args = BTreeMap::from([("suite".into(), JsonValue::String("game".into()))]);
    let repeat_cmd = ControlCommand::from_tool_call("open_suite", &JsonValue::Object(repeat_args))?;
    let repeat_res = server.execute(repeat_cmd)?;
    let repeat_created = repeat_res
        .as_object()
        .and_then(|o| o.get("created_session_ids"))
        .and_then(JsonValue::as_array)
        .ok_or("missing repeat created_session_ids")?;
    assert!(
        repeat_created.is_empty(),
        "re-invoking open_suite must be idempotent and reuse existing folder + sessions"
    );

    Ok(())
}
