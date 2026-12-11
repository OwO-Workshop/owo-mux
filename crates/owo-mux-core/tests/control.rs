#![cfg(feature = "sim")]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use owo_mux_core::{
    ArtifactError, BuddySpecies, CapabilityTier, ControlCommand, ControlError, ControlPeerOrigin,
    ControlServer, CoreError, CycleDirection, DEFAULT_CONTROL_SOCKET_RELATIVE_PATH,
    DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS, FocusTarget, HealthReport, HealthStatus, Host,
    HostConnectionStatus, HostId, JSONRPC_CAPABILITY_DENIED, JSONRPC_INVALID_PARAMS,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JsonValue, MAX_GHOSTTY_CONFIG_BYTES,
    MAX_PROCESS_ANCESTRY_DEPTH, MAX_SEND_KEYS_BYTES, MAX_UNIX_SOCKET_PATH_BYTES,
    MCP_PROTOCOL_VERSION, MCP_SERVER_NAME, McpConfig, McpPolicy, McpServer,
    NotificationSettingsUpdate, PanelSlot, PowerEnvironment, PowerSource, RepoSlug,
    SessionId, SessionStatus, SettingsTab, SimControlServer, StatusBarSettingsUpdate,
    TerminalPalettePreset, ThemeColors, ThemeOverrides, ThemePreset, TicketFilter, TicketId,
    TicketRecord, TicketState, TicketSyncPhase, UiHeartbeat, UiNavigationTarget,
    classify_peer_origin, classify_peer_origin_with_tty, decode_base64,
    decode_control_health_response, decode_control_socket_response,
    default_app_control_socket_path, encode_control_ctl_request, encode_control_health_request,
    encode_control_socket_request, encode_key_input, evaluate_ui_heartbeat,
    handle_control_socket_line_with_health, handle_control_socket_line_with_health_and_origin,
    parse_json, parse_mcp_config, parse_terminal_key_name, tool_tier_by_name,
    validate_unix_socket_path,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SAMPLE_MINIMAL_WASM: &[u8] = &[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

struct TempFixtureDir {
    path: PathBuf,
}

impl TempFixtureDir {
    fn new(name: &str) -> Result<Self, std::io::Error> {
        let unique = format!(
            "owo-mux-core-control-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn call_mcp<S: ControlServer>(
    server: &mut McpServer<S>,
    request_json: &str,
) -> Result<JsonValue, Box<dyn std::error::Error>> {
    let response = server
        .handle_json_line(request_json)
        .ok_or("expected JSON-RPC response line")?;
    Ok(parse_json(&response)?)
}

fn call_tool<S: ControlServer>(
    server: &mut McpServer<S>,
    id: i64,
    tool_name: &str,
    arguments: JsonValue,
) -> Result<JsonValue, Box<dyn std::error::Error>> {
    let mut params = BTreeMap::new();
    params.insert("name".into(), JsonValue::String(tool_name.into()));
    params.insert("arguments".into(), arguments);

    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert("method".into(), JsonValue::String("tools/call".into()));
    req.insert("params".into(), JsonValue::Object(params));

    call_mcp(server, &JsonValue::Object(req).to_json_string())
}

fn extract_tool_payload(response: &JsonValue) -> Result<JsonValue, Box<dyn std::error::Error>> {
    let result = response
        .get("result")
        .ok_or_else(|| format!("expected result object, got: {}", response.to_json_string()))?;
    assert_ne!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(true),
        "tool returned isError=true: {}",
        response.to_json_string()
    );
    let content = result
        .get("content")
        .and_then(JsonValue::as_array)
        .ok_or("missing result.content array")?;
    let first_text = content
        .first()
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .ok_or("missing result.content[0].text")?;
    Ok(parse_json(first_text)?)
}

fn sample_ticket(number: u64, title: &str) -> Result<TicketRecord, CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    Ok(TicketRecord {
        id: repo.ticket_id(number),
        repository: repo,
        number,
        title: title.into(),
        url: format!("https://github.com/owo-workshop/owo-mux/issues/{number}"),
        body: "Part of #10".into(),
        labels: vec!["ready-for-agent".into()],
        assignees: Vec::new(),
        is_open: true,
        parent_number: Some(10),
        sub_issue_total: 0,
        sub_issue_completed: 0,
        open_blocker_count: 0,
        blocked_by_numbers: Vec::new(),
        updated_at: None,
        author: None,
        comment_count: 0,
    })
}

#[test]
fn json_round_trip_escapes_surrogates_and_rejects_malformed_input() -> TestResult {
    let raw = r#"{"text":"line1\nline2\t\"quoted\"\\\uD83D\uDE80","neg":-42,"ok":true,"nil":null,"arr":[1,2,3]}"#;
    let parsed = parse_json(raw)?;
    assert_eq!(
        parsed.get("text").and_then(JsonValue::as_str),
        Some("line1\nline2\t\"quoted\"\\\u{1F680}")
    );
    assert_eq!(parsed.get("neg").and_then(JsonValue::as_i64), Some(-42));
    assert_eq!(parsed.get("ok").and_then(JsonValue::as_bool), Some(true));
    assert!(matches!(parsed.get("nil"), Some(JsonValue::Null)));

    let serialized = parsed.to_json_string();
    assert!(!serialized.contains('\n'));
    assert_eq!(parse_json(&serialized)?, parsed);

    assert!(matches!(
        parse_json("{invalid"),
        Err(ControlError::ParseError(_))
    ));
    assert!(matches!(parse_json("01"), Err(ControlError::ParseError(_))));
    assert!(matches!(
        parse_json("{} trailing"),
        Err(ControlError::ParseError(_))
    ));

    let too_deep = format!("{}{}", "[".repeat(65), "]".repeat(65));
    assert!(matches!(
        parse_json(&too_deep),
        Err(ControlError::ParseError(_))
    ));
    Ok(())
}

#[test]
fn base64_decoder_validates_padding_and_rejects_invalid_bytes() -> TestResult {
    // 1x1 opaque red RGBA pixel [255, 0, 0, 255] -> "/wAA/w=="
    assert_eq!(decode_base64("/wAA/w==")?, vec![255, 0, 0, 255]);
    assert_eq!(decode_base64(" /wAA\n/w== ")?, vec![255, 0, 0, 255]);
    assert_eq!(decode_base64("")?, Vec::<u8>::new());
    assert!(matches!(
        decode_base64("abc"),
        Err(ControlError::InvalidParams { .. })
    ));
    assert!(matches!(
        decode_base64("@@@@"),
        Err(ControlError::InvalidParams { .. })
    ));
    Ok(())
}

#[test]
fn mcp_config_parses_opt_in_and_fails_loudly_on_typos() -> TestResult {
    let default_cfg = parse_mcp_config("")?;
    assert_eq!(default_cfg.allow_orchestrate, None);
    assert_eq!(default_cfg.socket_path, None);

    let full_toml = r#"
[hosts.devbox]
ssh_alias = "devbox"

[tickets]
watched_repos = ["owo-workshop/owo-mux"]

[mcp]
allow_orchestrate = true
socket_path = "/tmp/cb-test.sock"
"#;
    let parsed = parse_mcp_config(full_toml)?;
    assert_eq!(parsed.allow_orchestrate, Some(true));
    assert_eq!(parsed.socket_path, Some(PathBuf::from("/tmp/cb-test.sock")));

    let typo_toml = "[mcp]\nallow_orchestrote = true\n";
    assert!(matches!(
        parse_mcp_config(typo_toml),
        Err(CoreError::InvalidConfig { .. })
    ));

    let bad_type = "[mcp]\nallow_orchestrate = \"yes\"\n";
    assert!(matches!(
        parse_mcp_config(bad_type),
        Err(CoreError::InvalidConfig { .. })
    ));

    let missing = McpConfig::load_from_path(Path::new("/nonexistent/owo/mux.toml"))?;
    assert_eq!(missing.allow_orchestrate, None);
    Ok(())
}

#[test]
fn unix_socket_path_defaults_and_enforces_macos_sun_path_boundary() -> TestResult {
    let default_path = default_app_control_socket_path(Path::new("/home/user"));
    assert_eq!(
        default_path,
        PathBuf::from("/home/user/Library/Application Support/owo/mux/control.sock")
    );
    assert_eq!(
        default_path,
        PathBuf::from("/home/user").join(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH)
    );

    let explicit_override = PathBuf::from("/tmp/custom-owo.sock");
    let primary = McpConfig::default().resolve_socket_path(Some(&explicit_override))?;
    assert_eq!(primary, explicit_override);

    let configured_cfg = McpConfig {
        allow_orchestrate: Some(false),
        socket_path: Some(PathBuf::from("/tmp/configured-owo.sock")),
    };
    let cfg_primary = configured_cfg.resolve_socket_path(None)?;
    assert_eq!(cfg_primary, PathBuf::from("/tmp/configured-owo.sock"));

    let exact_limit = PathBuf::from(format!("/{}", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES - 1)));
    assert_eq!(exact_limit.as_os_str().len(), MAX_UNIX_SOCKET_PATH_BYTES);
    validate_unix_socket_path(&exact_limit)?;

    let one_over = PathBuf::from(format!("/{}", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES)));
    assert_eq!(one_over.as_os_str().len(), MAX_UNIX_SOCKET_PATH_BYTES + 1);
    assert!(matches!(
        validate_unix_socket_path(&one_over),
        Err(ControlError::SocketPathTooLong { .. })
    ));
    Ok(())
}

#[test]
fn mcp_handshake_ping_notifications_and_capability_gated_tools_list() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut default_server = McpServer::new(McpPolicy::with_orchestrate(false), sim);

    let init = call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
    )?;
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(JsonValue::as_str),
        Some(MCP_PROTOCOL_VERSION)
    );
    assert_eq!(MCP_SERVER_NAME, "owo-mux");
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(JsonValue::as_str),
        Some("owo-mux")
    );

    assert_eq!(
        default_server
            .handle_json_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
        None
    );

    let ping = call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    )?;
    assert!(ping.get("result").and_then(JsonValue::as_object).is_some());

    let listed = call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
    )?;
    let tool_names: Vec<&str> = listed
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools array")?
        .iter()
        .filter_map(|tool| tool.get("name").and_then(JsonValue::as_str))
        .collect();

    assert_eq!(tool_names.len(), 94);
    for expected in [
        "owo_mux_get_state",
        "owo_mux_get_settings",
        "owo_mux_get_recent_logs",
        "owo_mux_update_settings",
        "owo_mux_list_terminal_themes",
        "owo_mux_import_ghostty_config",
        "owo_mux_send_toast",
        "owo_mux_dismiss_toasts",
        "owo_mux_navigate_ui",
        "owo_mux_toggle_debug_hud",
        "owo_mux_run_debug_benchmark",
        "owo_mux_list_panels",
        "owo_mux_toggle_panel",
        "owo_mux_reset_layout",
        "owo_mux_open_artifact",
        "owo_mux_close_artifact",
        "owo_mux_open_ui_surface",
        "owo_mux_close_ui_surface",
        "owo_mux_close_center_view",
        "owo_mux_register_wasm_panel",
        "owo_mux_reload_panel",
        "owo_mux_set_layout",
        "owo_mux_set_theme",
        "owo_mux_create_palette",
        "owo_mux_list_palettes",
        "owo_mux_delete_palette",
        "owo_mux_create_ambient",
        "owo_mux_list_ambients",
        "owo_mux_delete_ambient",
        "owo_mux_create_buddy_sprite",
        "owo_mux_list_buddy_sprites",
        "owo_mux_delete_buddy_sprite",
        "owo_mux_get_keep_alive_status",
        "owo_mux_toggle_keep_alive",
        "owo_mux_request_lid_sleep_approval",
        "owo_mux_set_buddy_species",
        "owo_mux_set_buddy_sprite",
        "owo_mux_set_buddy_note",
        "owo_mux_rename_session",
        "owo_mux_list_sessions",
        "owo_mux_get_session_status",
        "owo_mux_register_external_app_session",
        "owo_mux_release_external_app_session",
        "owo_mux_set_session_status",
        "owo_mux_get_session_stage_rect",
        "owo_mux_list_configured_apps",
        "owo_mux_list_presets",
        "owo_mux_save_preset",
        "owo_mux_focus_session",
        "owo_mux_cycle_session",
        "owo_mux_focus_next_attention",
        "owo_mux_activate",
        "owo_mux_list_tickets",
        "owo_mux_set_ticket_filter",
        "owo_mux_focus_ticket",
    ] {
        assert!(
            tool_names.contains(&expected),
            "missing default tool {expected}"
        );
    }
    for forbidden in [
        "owo_mux_create_session",
        "owo_mux_dispatch_ticket",
        "owo_mux_open_ticket_launcher",
        "owo_mux_select_launcher_host",
        "owo_mux_select_launcher_agent",
        "owo_mux_confirm_ticket_launcher",
        "owo_mux_cancel_ticket_launcher",
        "owo_mux_send_keys",
        "owo_mux_close_session",
        "owo_mux_read_terminal",
        "owo_mux_capture_screenshot",
        "owo_mux_launch_configured_app",
        "owo_mux_launch_preset",
        "owo_mux_add_remote_host",
        "owo_mux_remove_remote_host",
        "owo_mux_manage_addon",
        "owo_mux_quit",
    ] {
        assert!(
            !tool_names.contains(&forbidden),
            "default tier must not advertise orchestrate tool {forbidden}"
        );
    }

    let sim_opt_in = SimControlServer::new_with_local_session()?;
    let mut opt_in_server = McpServer::new(McpPolicy::with_orchestrate(true), sim_opt_in);
    let listed_opt_in = call_mcp(
        &mut opt_in_server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
    )?;
    let opt_in_names: Vec<&str> = listed_opt_in
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing opt-in tools array")?
        .iter()
        .filter_map(|tool| tool.get("name").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(opt_in_names.len(), 129);
    for orchestrate_tool in [
        "owo_mux_create_session",
        "owo_mux_dispatch_ticket",
        "owo_mux_open_ticket_launcher",
        "owo_mux_select_launcher_host",
        "owo_mux_select_launcher_agent",
        "owo_mux_confirm_ticket_launcher",
        "owo_mux_cancel_ticket_launcher",
        "owo_mux_send_keys",
        "owo_mux_close_session",
        "owo_mux_read_terminal",
        "owo_mux_capture_screenshot",
        "owo_mux_launch_preset",
        "owo_mux_open_suite",
        "owo_mux_add_remote_host",
        "owo_mux_remove_remote_host",
        "owo_mux_manage_addon",
        "owo_mux_quit",
    ] {
        assert!(opt_in_names.contains(&orchestrate_tool));
    }

    let parse_err = call_mcp(&mut default_server, "{not json")?;
    assert_eq!(
        parse_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_PARSE_ERROR)
    );
    let method_err = call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":5,"method":"unknown/method"}"#,
    )?;
    assert_eq!(
        method_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_METHOD_NOT_FOUND)
    );
    Ok(())
}

#[test]
fn default_tier_customize_and_read_tools_succeed_end_to_end() -> TestResult {
    let temp = TempFixtureDir::new("default-tools")?;
    let html_file = temp.path().join("report.html");
    fs::write(&html_file, "<!doctype html><h1>Report</h1>")?;

    let wasm_dir = temp.path().join("viz-wasm");
    fs::create_dir_all(&wasm_dir)?;
    fs::write(
        wasm_dir.join("index.html"),
        "<!doctype html><canvas></canvas>",
    )?;
    fs::write(wasm_dir.join("module.wasm"), SAMPLE_MINIMAL_WASM)?;

    let mut sim = SimControlServer::new_with_local_session()?;
    let second_session = sim
        .runtime_mut()
        .spawn_local_session("claude".into(), Some("/tmp/repo".into()))?;
    sim.set_tickets(vec![sample_ticket(18, "Build MCP server")?]);

    let mut server = McpServer::new(McpPolicy::default(), sim);

    let panels_resp = extract_tool_payload(&call_tool(
        &mut server,
        1,
        "list_panels",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        panels_resp
            .get("panels")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(6)
    );

    let mut url_args = BTreeMap::new();
    url_args.insert(
        "target".into(),
        JsonValue::String("https://example.com/preview".into()),
    );
    let open_url = extract_tool_payload(&call_tool(
        &mut server,
        2,
        "open_artifact",
        JsonValue::Object(url_args),
    )?)?;
    assert_eq!(
        open_url.get("opened_in").and_then(JsonValue::as_str),
        Some("default_browser")
    );
    assert!(
        !server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
    );

    let mut html_args = BTreeMap::new();
    html_args.insert(
        "target".into(),
        JsonValue::String(html_file.to_string_lossy().into_owned()),
    );
    let open_html = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "open_artifact",
        JsonValue::Object(html_args),
    )?)?;
    assert_eq!(
        open_html.get("kind").and_then(JsonValue::as_str),
        Some("local_html_file")
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
    );

    let mut wasm_args = BTreeMap::new();
    wasm_args.insert("id".into(), JsonValue::String("metrics-viz".into()));
    wasm_args.insert(
        "path".into(),
        JsonValue::String(wasm_dir.to_string_lossy().into_owned()),
    );
    wasm_args.insert("title".into(), JsonValue::String("Metrics Viz".into()));
    let reg_wasm = extract_tool_payload(&call_tool(
        &mut server,
        4,
        "register_wasm_panel",
        JsonValue::Object(wasm_args),
    )?)?;
    assert_eq!(
        reg_wasm.get("id").and_then(JsonValue::as_str),
        Some("metrics-viz")
    );
    assert_eq!(
        reg_wasm.get("kind").and_then(JsonValue::as_str),
        Some("wasm_module_directory")
    );

    let mut reload_args = BTreeMap::new();
    reload_args.insert("panel_id".into(), JsonValue::String("metrics-viz".into()));
    let reloaded = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "reload_panel",
        JsonValue::Object(reload_args),
    )?)?;
    assert_eq!(
        reloaded.get("reloaded").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        reloaded.get("panel_id").and_then(JsonValue::as_str),
        Some("metrics-viz")
    );

    let mut layout_args = BTreeMap::new();
    layout_args.insert("preset".into(), JsonValue::String("focus".into()));
    layout_args.insert("tickets".into(), JsonValue::Bool(true));
    let layout = extract_tool_payload(&call_tool(
        &mut server,
        6,
        "set_layout",
        JsonValue::Object(layout_args),
    )?)?;
    assert_eq!(
        layout.get("sidebar").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        layout.get("tickets").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Sidebar)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
    );

    let mut hide_sidebar_args = BTreeMap::new();
    hide_sidebar_args.insert("preset".into(), JsonValue::String("focus".into()));
    hide_sidebar_args.insert("sidebar".into(), JsonValue::Bool(false));
    let hide_sidebar_resp = call_tool(
        &mut server,
        60,
        "set_layout",
        JsonValue::Object(hide_sidebar_args),
    )?;
    assert_eq!(
        hide_sidebar_resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Sidebar)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
    );

    let mut overrides = BTreeMap::new();
    overrides.insert("border_accent".into(), JsonValue::String("#FF5500".into()));
    let mut theme_args = BTreeMap::new();
    theme_args.insert("preset".into(), JsonValue::String("nord".into()));
    theme_args.insert("overrides".into(), JsonValue::Object(overrides));
    let theme_resp = extract_tool_payload(&call_tool(
        &mut server,
        7,
        "set_theme",
        JsonValue::Object(theme_args),
    )?)?;
    assert_eq!(
        theme_resp.get("preset").and_then(JsonValue::as_str),
        Some("nord")
    );
    assert_eq!(server.backend().theme_colors().border_accent, 0xFF5500);
    assert_eq!(
        server.backend().theme_colors().bg_window,
        ThemeColors::from_preset(ThemePreset::Nord).bg_window
    );

    let mut species_args = BTreeMap::new();
    species_args.insert("session_id".into(), JsonValue::Integer(1));
    species_args.insert("species".into(), JsonValue::String("clack".into()));
    let species_resp = extract_tool_payload(&call_tool(
        &mut server,
        80,
        "set_buddy_species",
        JsonValue::Object(species_args),
    )?)?;
    assert_eq!(
        species_resp.get("species").and_then(JsonValue::as_str),
        Some("clack")
    );
    let buddies_species = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies_species[0].species, BuddySpecies::Clack);

    let mut trophy_args = BTreeMap::new();
    trophy_args.insert("session_id".into(), JsonValue::Integer(1));
    trophy_args.insert("species".into(), JsonValue::String("wisp".into()));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        81,
        "set_buddy_species",
        JsonValue::Object(trophy_args),
    )?)?;
    let buddies_trophy = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies_trophy[0].species, BuddySpecies::Wisp);

    let mut bad_species_args = BTreeMap::new();
    bad_species_args.insert("session_id".into(), JsonValue::Integer(1));
    bad_species_args.insert("species".into(), JsonValue::String("dragon".into()));
    let bad_species_resp = call_tool(
        &mut server,
        82,
        "set_buddy_species",
        JsonValue::Object(bad_species_args),
    )?;
    assert_eq!(
        bad_species_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut extra_key_args = BTreeMap::new();
    extra_key_args.insert("session_id".into(), JsonValue::Integer(1));
    extra_key_args.insert("species".into(), JsonValue::String("pincer".into()));
    extra_key_args.insert("clear".into(), JsonValue::Bool(true));
    let extra_key_resp = call_tool(
        &mut server,
        83,
        "set_buddy_species",
        JsonValue::Object(extra_key_args),
    )?;
    assert_eq!(
        extra_key_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut unknown_session_args = BTreeMap::new();
    unknown_session_args.insert("session_id".into(), JsonValue::Integer(999));
    unknown_session_args.insert("species".into(), JsonValue::String("pincer".into()));
    let unknown_session_resp = call_tool(
        &mut server,
        84,
        "set_buddy_species",
        JsonValue::Object(unknown_session_args),
    )?;
    assert_eq!(
        unknown_session_resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let buddies_unchanged = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies_unchanged[0].species, BuddySpecies::Wisp);

    let mut sprite_args = BTreeMap::new();
    sprite_args.insert("session_id".into(), JsonValue::Integer(1));
    sprite_args.insert("species".into(), JsonValue::String("spark".into()));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        8,
        "set_buddy_sprite",
        JsonValue::Object(sprite_args),
    )?)?;
    let buddies = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies[0].species, BuddySpecies::Spark);

    let mut custom = BTreeMap::new();
    custom.insert("width".into(), JsonValue::Integer(1));
    custom.insert("height".into(), JsonValue::Integer(1));
    custom.insert("rgba_base64".into(), JsonValue::String("/wAA/w==".into()));
    let mut custom_args = BTreeMap::new();
    custom_args.insert("session_id".into(), JsonValue::Integer(1));
    custom_args.insert("custom_rgba".into(), JsonValue::Object(custom));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        9,
        "set_buddy_sprite",
        JsonValue::Object(custom_args),
    )?)?;
    let buddies_custom = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert!(buddies_custom[0].custom_sprite.is_some());

    let mut note_args = BTreeMap::new();
    note_args.insert("session_id".into(), JsonValue::Integer(1));
    note_args.insert("note".into(), JsonValue::String("running tests".into()));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        10,
        "set_buddy_note",
        JsonValue::Object(note_args),
    )?)?;
    let buddies_note = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies_note[0].note.as_deref(), Some("running tests"));

    let mut clear_note_args = BTreeMap::new();
    clear_note_args.insert("session_id".into(), JsonValue::Integer(1));
    clear_note_args.insert("note".into(), JsonValue::Null);
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        11,
        "set_buddy_note",
        JsonValue::Object(clear_note_args),
    )?)?;
    let buddies_cleared = server
        .backend()
        .buddies()
        .project_buddies(server.backend().runtime().controller(), 0);
    assert_eq!(buddies_cleared[0].note, None);

    let sessions_resp = extract_tool_payload(&call_tool(
        &mut server,
        12,
        "list_sessions",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let sessions_arr = sessions_resp
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or("missing sessions array")?;
    assert_eq!(sessions_arr.len(), 2);
    assert_eq!(
        sessions_arr[0]
            .get("buddy_species")
            .and_then(JsonValue::as_str),
        Some("pincer")
    );
    assert_eq!(
        sessions_arr[1]
            .get("buddy_species")
            .and_then(JsonValue::as_str),
        Some("owo_bot")
    );

    let mut status_args = BTreeMap::new();
    status_args.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(second_session.raw())?),
    );
    let status_resp = extract_tool_payload(&call_tool(
        &mut server,
        13,
        "get_session_status",
        JsonValue::Object(status_args),
    )?)?;
    assert_eq!(
        status_resp.get("title").and_then(JsonValue::as_str),
        Some("claude")
    );
    assert_eq!(
        status_resp.get("status").and_then(JsonValue::as_str),
        Some("running")
    );

    let mut focus_args = BTreeMap::new();
    focus_args.insert("session_id".into(), JsonValue::Integer(1));
    let focus_resp = extract_tool_payload(&call_tool(
        &mut server,
        14,
        "focus_session",
        JsonValue::Object(focus_args),
    )?)?;
    assert_eq!(
        focus_resp
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        server.backend().runtime().controller().active_session_id(),
        Some(SessionId::new(1))
    );

    let tickets_resp = extract_tool_payload(&call_tool(
        &mut server,
        15,
        "list_tickets",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let tickets_arr = tickets_resp
        .get("tickets")
        .and_then(JsonValue::as_array)
        .ok_or("missing tickets array")?;
    assert_eq!(tickets_arr.len(), 1);
    assert_eq!(
        tickets_arr[0].get("id").and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux#18")
    );
    assert_eq!(
        tickets_arr[0].get("state").and_then(JsonValue::as_str),
        Some("frontier")
    );
    Ok(())
}

#[test]
fn orchestrate_tools_fail_closed_by_default_and_leave_state_unchanged() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    sim.set_tickets(vec![sample_ticket(18, "Build MCP server")?]);
    let mut server = McpServer::new(McpPolicy::with_orchestrate(false), sim);

    let initial_session_count = server.backend().runtime().controller().sessions().len();
    assert_eq!(initial_session_count, 1);

    let mut create_args = BTreeMap::new();
    create_args.insert("title".into(), JsonValue::String("sneaky".into()));
    let create_resp = call_tool(
        &mut server,
        1,
        "create_session",
        JsonValue::Object(create_args),
    )?;
    assert_eq!(
        create_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    assert_eq!(
        server.backend().runtime().controller().sessions().len(),
        initial_session_count
    );

    let mut dispatch_args = BTreeMap::new();
    dispatch_args.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#18".into()),
    );
    let dispatch_resp = call_tool(
        &mut server,
        2,
        "dispatch_ticket",
        JsonValue::Object(dispatch_args),
    )?;
    assert_eq!(
        dispatch_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .linked_sessions_by_ticket()
            .is_empty()
    );

    let mut keys_args = BTreeMap::new();
    keys_args.insert("session_id".into(), JsonValue::Integer(1));
    keys_args.insert("text".into(), JsonValue::String("rm -rf /".into()));
    keys_args.insert("enter".into(), JsonValue::Bool(true));
    let keys_resp = call_tool(&mut server, 3, "send_keys", JsonValue::Object(keys_args))?;
    assert_eq!(
        keys_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    assert_eq!(
        server
            .backend()
            .runtime()
            .session_backend()
            .written_input(SessionId::new(1)),
        Some(&b""[..])
    );
    Ok(())
}

#[test]
fn orchestrate_tools_succeed_when_explicitly_opted_in() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    sim.set_tickets(vec![sample_ticket(18, "Build MCP server")?]);
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let mut create_args = BTreeMap::new();
    create_args.insert("title".into(), JsonValue::String("worker".into()));
    create_args.insert(
        "working_directory".into(),
        JsonValue::String("/tmp/work".into()),
    );
    let created = extract_tool_payload(&call_tool(
        &mut server,
        1,
        "create_session",
        JsonValue::Object(create_args),
    )?)?;
    let created_id = created
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing created session_id")?;
    assert_eq!(created_id, 2);

    let mut keys_args = BTreeMap::new();
    keys_args.insert("session_id".into(), JsonValue::Integer(2));
    keys_args.insert("text".into(), JsonValue::String("cargo test".into()));
    keys_args.insert("enter".into(), JsonValue::Bool(true));
    let sent = extract_tool_payload(&call_tool(
        &mut server,
        2,
        "send_keys",
        JsonValue::Object(keys_args),
    )?)?;
    assert_eq!(sent.get("sent_bytes").and_then(JsonValue::as_u64), Some(11));
    assert_eq!(
        server
            .backend()
            .runtime()
            .session_backend()
            .written_input(SessionId::new(2)),
        Some(&b"cargo test\r"[..])
    );

    let mut dispatch_args = BTreeMap::new();
    dispatch_args.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#18".into()),
    );
    dispatch_args.insert("host_id".into(), JsonValue::String("local".into()));
    dispatch_args.insert("agent".into(), JsonValue::String("claude".into()));
    let dispatched = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "dispatch_ticket",
        JsonValue::Object(dispatch_args),
    )?)?;
    let dispatched_session_id = dispatched
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing dispatched session_id")?;
    assert_eq!(dispatched_session_id, 3);
    assert_eq!(
        server
            .backend()
            .runtime()
            .controller()
            .linked_sessions_by_ticket()
            .get(&TicketId::new("owo-workshop/owo-mux#18")),
        Some(&SessionId::new(3))
    );
    assert_eq!(
        server.backend().runtime().controller().tickets()[0].state,
        TicketState::Active
    );

    let mut oversized_args = BTreeMap::new();
    oversized_args.insert("session_id".into(), JsonValue::Integer(2));
    oversized_args.insert(
        "text".into(),
        JsonValue::String("x".repeat(MAX_SEND_KEYS_BYTES + 1)),
    );
    let oversized_resp = call_tool(
        &mut server,
        4,
        "send_keys",
        JsonValue::Object(oversized_args),
    )?;
    assert_eq!(
        oversized_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let round_trip_cmd = ControlCommand::SendKeys {
        session_id: Some(SessionId::new(2)),
        text: "echo ok".into(),
        keys: Vec::new(),
        enter: true,
        bracketed_paste: false,
    };
    assert_eq!(round_trip_cmd.tier(), CapabilityTier::Orchestrate);
    let re_parsed = ControlCommand::from_tool_call(
        round_trip_cmd.tool_name(),
        &round_trip_cmd.to_wire_params(),
    )?;
    assert_eq!(re_parsed, round_trip_cmd);

    let mut list_args = BTreeMap::new();
    list_args.insert(
        "host_id".into(),
        JsonValue::String(HostId::new("local").to_string()),
    );
    list_args.insert(
        "status".into(),
        JsonValue::String(SessionStatus::Running.as_str().into()),
    );
    let filtered = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "list_sessions",
        JsonValue::Object(list_args),
    )?)?;
    assert_eq!(
        filtered
            .get("sessions")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(3)
    );
    Ok(())
}

#[test]
fn two_sided_boundaries_jsonrpc_envelope_auth_order_and_schema_compliance() -> TestResult {
    let exact_depth = format!("{}{}", "[".repeat(64), "]".repeat(64));
    assert!(parse_json(&exact_depth).is_ok());
    let over_depth = format!("{}{}", "[".repeat(65), "]".repeat(65));
    assert!(matches!(
        parse_json(&over_depth),
        Err(ControlError::ParseError(_))
    ));

    let mut server = McpServer::new(
        McpPolicy::with_orchestrate(false),
        SimControlServer::new_with_local_session()?,
    );
    let empty_obj_resp = call_mcp(&mut server, "{}")?;
    assert_eq!(
        empty_obj_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(owo_mux_core::JSONRPC_INVALID_REQUEST)
    );
    let bad_id_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
    )?;
    assert_eq!(
        bad_id_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(owo_mux_core::JSONRPC_INVALID_REQUEST)
    );

    let denied_before_parse = call_tool(
        &mut server,
        10,
        "send_keys",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        denied_before_parse
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let mut reserved_args = BTreeMap::new();
    reserved_args.insert("id".into(), JsonValue::String("artifact".into()));
    reserved_args.insert("path".into(), JsonValue::String("/tmp/viz".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("register_wasm_panel", &JsonValue::Object(reserved_args)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut exact_id = BTreeMap::new();
    exact_id.insert(
        "id".into(),
        JsonValue::String("a".repeat(owo_mux_core::MAX_WASM_PANEL_ID_LEN)),
    );
    exact_id.insert("path".into(), JsonValue::String("/tmp/viz".into()));
    assert!(
        ControlCommand::from_tool_call("register_wasm_panel", &JsonValue::Object(exact_id)).is_ok()
    );

    let mut over_id = BTreeMap::new();
    over_id.insert(
        "id".into(),
        JsonValue::String("a".repeat(owo_mux_core::MAX_WASM_PANEL_ID_LEN + 1)),
    );
    over_id.insert("path".into(), JsonValue::String("/tmp/viz".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("register_wasm_panel", &JsonValue::Object(over_id)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut opt_in = McpServer::new(
        McpPolicy::with_orchestrate(true),
        SimControlServer::new_with_local_session()?,
    );
    let list_resp = call_mcp(
        &mut opt_in,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )?;
    let tools = list_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools")?;
    let create_tool = tools
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_create_session"))
        .ok_or("missing create_session")?;
    assert_eq!(
        create_tool
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.get("args"))
            .and_then(|a| a.get("items"))
            .and_then(|i| i.get("type"))
            .and_then(JsonValue::as_str),
        Some("string")
    );
    let note_tool = tools
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_set_buddy_note"))
        .ok_or("missing set_buddy_note")?;
    assert_eq!(
        note_tool
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.get("note"))
            .and_then(|n| n.get("type"))
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );

    let mut exact_keys = BTreeMap::new();
    exact_keys.insert("session_id".into(), JsonValue::Integer(1));
    exact_keys.insert(
        "text".into(),
        JsonValue::String("x".repeat(MAX_SEND_KEYS_BYTES)),
    );
    assert!(ControlCommand::from_tool_call("send_keys", &JsonValue::Object(exact_keys)).is_ok());

    let mut enter_only = BTreeMap::new();
    enter_only.insert("session_id".into(), JsonValue::Integer(1));
    enter_only.insert("text".into(), JsonValue::String(String::new()));
    enter_only.insert("enter".into(), JsonValue::Bool(true));
    let enter_resp = extract_tool_payload(&call_tool(
        &mut opt_in,
        2,
        "send_keys",
        JsonValue::Object(enter_only),
    )?)?;
    assert_eq!(
        enter_resp.get("sent_bytes").and_then(JsonValue::as_u64),
        Some(1)
    );

    let mut sim_dup = SimControlServer::new_with_local_session()?;
    sim_dup.set_tickets(vec![sample_ticket(18, "MCP server")?]);
    let mut dup_server = McpServer::new(McpPolicy::with_orchestrate(true), sim_dup);
    let mut disp_args = BTreeMap::new();
    disp_args.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#18".into()),
    );
    let _first = extract_tool_payload(&call_tool(
        &mut dup_server,
        1,
        "dispatch_ticket",
        JsonValue::Object(disp_args.clone()),
    )?)?;
    let second = call_tool(
        &mut dup_server,
        2,
        "dispatch_ticket",
        JsonValue::Object(disp_args),
    )?;
    assert_eq!(
        second
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        dup_server.backend().runtime().controller().sessions().len(),
        2
    );

    let multi_toml = r#"
[tickets]
watched_repos = [
    "owo-workshop/owo-mux",
]

[mcp]
allow_orchestrate = true
socket_path = "~/Library/Application Support/owo/mux/control.sock"
"#;
    let parsed_cfg = parse_mcp_config(multi_toml)?;
    assert_eq!(parsed_cfg.allow_orchestrate, Some(true));
    assert_eq!(
        parsed_cfg.socket_path,
        Some(PathBuf::from(
            "~/Library/Application Support/owo/mux/control.sock"
        ))
    );
    Ok(())
}

#[test]
fn activate_tool_and_optional_activate_flags_round_trip_and_track_activations() -> TestResult {
    let activate_cmd =
        ControlCommand::from_tool_call("activate", &JsonValue::Object(BTreeMap::new()))?;
    assert_eq!(activate_cmd, ControlCommand::Activate);
    assert_eq!(activate_cmd.tier(), CapabilityTier::Read);
    assert_eq!(activate_cmd.tool_name(), "activate");
    assert_eq!(
        ControlCommand::from_tool_call(activate_cmd.tool_name(), &activate_cmd.to_wire_params())?,
        ControlCommand::Activate
    );

    let mut bad_activate_args = BTreeMap::new();
    bad_activate_args.insert("force".into(), JsonValue::Bool(true));
    assert!(matches!(
        ControlCommand::from_tool_call("activate", &JsonValue::Object(bad_activate_args)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut focus_default = BTreeMap::new();
    focus_default.insert("session_id".into(), JsonValue::Integer(1));
    let focus_default_cmd =
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(focus_default))?;
    assert_eq!(
        focus_default_cmd,
        ControlCommand::FocusSession {
            target: FocusTarget::SessionId(SessionId::new(1)),
            activate: true,
        }
    );
    assert_eq!(focus_default_cmd.to_wire_params().get("activate"), None);
    let mut focus_null_activate = BTreeMap::new();
    focus_null_activate.insert("session_id".into(), JsonValue::Integer(1));
    focus_null_activate.insert("activate".into(), JsonValue::Null);
    assert_eq!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(focus_null_activate))?,
        focus_default_cmd
    );
    let mut focus_no_activate = BTreeMap::new();
    focus_no_activate.insert("session_id".into(), JsonValue::Integer(1));
    focus_no_activate.insert("activate".into(), JsonValue::Bool(false));
    let focus_cmd =
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(focus_no_activate))?;
    assert_eq!(
        focus_cmd,
        ControlCommand::FocusSession {
            target: FocusTarget::SessionId(SessionId::new(1)),
            activate: false,
        }
    );
    assert_eq!(
        focus_cmd.to_wire_params().get("activate"),
        Some(&JsonValue::Bool(false))
    );
    assert_eq!(
        ControlCommand::from_tool_call(focus_cmd.tool_name(), &focus_cmd.to_wire_params())?,
        focus_cmd
    );

    let mut focus_bad_activate = BTreeMap::new();
    focus_bad_activate.insert("session_id".into(), JsonValue::Integer(1));
    focus_bad_activate.insert("activate".into(), JsonValue::String("yes".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(focus_bad_activate)),
        Err(ControlError::InvalidParams { .. })
    ));

    let create_default =
        ControlCommand::from_tool_call("create_session", &JsonValue::Object(BTreeMap::new()))?;
    assert!(matches!(
        create_default,
        ControlCommand::CreateSession { activate: true, .. }
    ));
    assert_eq!(create_default.to_wire_params().get("activate"), None);
    let mut create_null_activate = BTreeMap::new();
    create_null_activate.insert("activate".into(), JsonValue::Null);
    assert_eq!(
        ControlCommand::from_tool_call("create_session", &JsonValue::Object(create_null_activate))?,
        create_default
    );
    let mut create_silent_args = BTreeMap::new();
    create_silent_args.insert("title".into(), JsonValue::String("bg".into()));
    create_silent_args.insert("activate".into(), JsonValue::Bool(false));
    let create_silent =
        ControlCommand::from_tool_call("create_session", &JsonValue::Object(create_silent_args))?;
    assert!(matches!(
        create_silent,
        ControlCommand::CreateSession {
            activate: false,
            ..
        }
    ));
    assert_eq!(
        ControlCommand::from_tool_call(create_silent.tool_name(), &create_silent.to_wire_params())?,
        create_silent
    );

    let mut sim = SimControlServer::new_with_local_session()?;
    let second = sim
        .runtime_mut()
        .spawn_local_session("second".into(), None)?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);
    assert_eq!(server.backend().window_activation_count(), 0);

    let act_payload = extract_tool_payload(&call_tool(
        &mut server,
        1,
        "activate",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        act_payload.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        act_payload
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(second.raw())
    );
    assert_eq!(server.backend().window_activation_count(), 1);

    let mut focus_args = BTreeMap::new();
    focus_args.insert("session_id".into(), JsonValue::Integer(1));
    let focused = extract_tool_payload(&call_tool(
        &mut server,
        2,
        "focus_session",
        JsonValue::Object(focus_args),
    )?)?;
    assert_eq!(
        focused.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(server.backend().window_activation_count(), 2);

    let mut focus_bg = BTreeMap::new();
    focus_bg.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(second.raw())?),
    );
    focus_bg.insert("activate".into(), JsonValue::Bool(false));
    let focused_bg = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "focus_session",
        JsonValue::Object(focus_bg),
    )?)?;
    assert_eq!(
        focused_bg.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        server.backend().runtime().controller().active_session_id(),
        Some(second)
    );
    assert_eq!(server.backend().window_activation_count(), 2);

    let created_fg = extract_tool_payload(&call_tool(
        &mut server,
        4,
        "create_session",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        created_fg.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(server.backend().window_activation_count(), 3);

    let mut create_bg_args = BTreeMap::new();
    create_bg_args.insert("activate".into(), JsonValue::Bool(false));
    let created_bg = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "create_session",
        JsonValue::Object(create_bg_args),
    )?)?;
    assert_eq!(
        created_bg.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(server.backend().window_activation_count(), 3);
    Ok(())
}

#[test]
fn ui_heartbeat_watchdog_boundaries_and_health_socket_protocol() -> TestResult {
    let threshold = DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS;

    assert_eq!(
        evaluate_ui_heartbeat(Some(10_000), 10_000 + threshold, threshold),
        (HealthStatus::Ok, Some(threshold))
    );
    assert_eq!(
        evaluate_ui_heartbeat(Some(10_000), 10_000 + threshold + 1, threshold),
        (HealthStatus::UiStalled, Some(threshold + 1))
    );
    assert_eq!(
        evaluate_ui_heartbeat(None, 20_000, threshold),
        (HealthStatus::UiStalled, None)
    );
    assert_eq!(
        evaluate_ui_heartbeat(Some(50_000), 49_500, threshold),
        (HealthStatus::Ok, Some(0))
    );

    let heartbeat = UiHeartbeat::new(Some(100_000), threshold);
    let ok_report = heartbeat.snapshot_at(100_000 + 250, 4242, Path::new("/tmp/cb.sock"), true);
    assert_eq!(ok_report.status, HealthStatus::Ok);
    assert!(ok_report.status.is_healthy());
    assert_eq!(ok_report.pid, Some(4242));
    assert_eq!(ok_report.heartbeat_age_ms, Some(250));
    assert_eq!(ok_report.allow_orchestrate, Some(true));
    assert_eq!(ok_report.socket_path, "/tmp/cb.sock");
    assert_eq!(ok_report.version, env!("CARGO_PKG_VERSION"));

    let stalled_report = heartbeat.snapshot_at(
        100_000 + threshold + 1,
        4242,
        Path::new("/tmp/cb.sock"),
        false,
    );
    assert_eq!(stalled_report.status, HealthStatus::UiStalled);
    assert!(!stalled_report.status.is_healthy());
    assert_eq!(stalled_report.heartbeat_age_ms, Some(threshold + 1));

    heartbeat.record_beat(100_000 + threshold + 1);
    let recovered = heartbeat.snapshot_at(
        100_000 + threshold + 50,
        4242,
        Path::new("/tmp/cb.sock"),
        false,
    );
    assert_eq!(recovered.status, HealthStatus::Ok);
    assert_eq!(recovered.heartbeat_age_ms, Some(49));

    let req_line = encode_control_health_request(7);
    let mut dispatch_called = false;
    let resp_line = handle_control_socket_line_with_health(
        &req_line,
        McpPolicy::default(),
        || ok_report.to_json(),
        |_cmd| {
            dispatch_called = true;
            Err(ControlError::ExecutionFailed("should not run".into()))
        },
    );
    assert!(!dispatch_called);
    let decoded: HealthReport = decode_control_health_response(7, &resp_line)?;
    assert_eq!(decoded, ok_report);

    assert_eq!(ok_report.ui_hang_count, Some(0));
    heartbeat.record_ui_hang();
    heartbeat.record_ui_hang();
    let hung_report = heartbeat.snapshot_at(100_000 + 250, 4242, Path::new("/tmp/cb.sock"), true);
    assert_eq!(hung_report.ui_hang_count, Some(2));
    assert_eq!(
        HealthReport::from_json(&hung_report.to_json())?,
        hung_report
    );
    let legacy_json = HealthReport::with_detail(
        HealthStatus::Error,
        "/tmp/cb.sock".into(),
        "older listener".into(),
    )
    .to_json();
    assert_eq!(HealthReport::from_json(&legacy_json)?.ui_hang_count, None);

    let empty_hb = UiHeartbeat::new(None, threshold);
    assert_eq!(empty_hb.last_beat_epoch_ms(), None);
    let zero_hb = UiHeartbeat::new(Some(0), threshold);
    assert_eq!(zero_hb.last_beat_epoch_ms(), Some(0));
    assert_eq!(
        zero_hb
            .snapshot_at(threshold, 1, Path::new("/tmp/cb.sock"), false)
            .status,
        HealthStatus::Ok
    );
    assert_eq!(
        zero_hb
            .snapshot_at(threshold + 1, 1, Path::new("/tmp/cb.sock"), false)
            .status,
        HealthStatus::UiStalled
    );
    empty_hb.record_beat(0);
    assert_eq!(empty_hb.last_beat_epoch_ms(), Some(0));

    let unsupported_resp =
        owo_mux_core::handle_control_socket_line(&req_line, McpPolicy::default(), |_cmd| {
            Err(ControlError::ExecutionFailed("should not run".into()))
        });
    assert!(matches!(
        decode_control_health_response(7, &unsupported_resp),
        Err(ControlError::MethodNotFound(_))
    ));

    assert!(matches!(
        decode_control_health_response(99, &resp_line),
        Err(ControlError::ParseError(_))
    ));
    assert!(matches!(
        decode_control_health_response(
            7,
            r#"{"jsonrpc":"2.0","id":7,"result":{"status":"bogus","socket_path":"/tmp/cb.sock","version":"0.1.0"}}"#
        ),
        Err(ControlError::ParseError(_))
    ));
    assert!(matches!(
        decode_control_health_response(
            7,
            r#"{"jsonrpc":"2.0","id":7,"result":{"status":"ok","pid":"not-a-num","socket_path":"/tmp/cb.sock","version":"0.1.0"}}"#
        ),
        Err(ControlError::ParseError(_))
    ));
    assert!(matches!(
        HealthReport::from_json(&JsonValue::Null),
        Err(ControlError::ParseError(_))
    ));
    Ok(())
}

#[test]
fn mcp_open_artifact_and_set_layout_switch_right_drawer_tabs_and_preserve_artifact() -> TestResult {
    let temp = TempFixtureDir::new("right-drawer-mcp")?;
    let wasm_dir = temp.path().join("drawer-wasm");
    fs::create_dir_all(&wasm_dir)?;
    fs::write(
        wasm_dir.join("index.html"),
        "<!doctype html><body>WASM</body>",
    )?;
    fs::write(wasm_dir.join("module.wasm"), SAMPLE_MINIMAL_WASM)?;
    let preview_html = temp.path().join("preview.html");
    fs::write(&preview_html, "<!doctype html><h1>Preview</h1>")?;

    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
    );
    assert!(
        !server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
    );

    let mut open_args = BTreeMap::new();
    open_args.insert(
        "target".into(),
        JsonValue::String(preview_html.to_string_lossy().into_owned()),
    );
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        1,
        "open_artifact",
        JsonValue::Object(open_args),
    )?)?;
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
    );
    assert!(
        !server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
    );

    let mut tickets_args = BTreeMap::new();
    tickets_args.insert("tickets".into(), JsonValue::Bool(true));
    let tickets_layout = extract_tool_payload(&call_tool(
        &mut server,
        2,
        "set_layout",
        JsonValue::Object(tickets_args),
    )?)?;
    assert_eq!(
        tickets_layout.get("tickets").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        tickets_layout.get("artifact").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut reload_args = BTreeMap::new();
    reload_args.insert("panel_id".into(), JsonValue::String("artifact".into()));
    let reloaded = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "reload_panel",
        JsonValue::Object(reload_args),
    )?)?;
    assert_eq!(
        reloaded.get("reloaded").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut review_args = BTreeMap::new();
    review_args.insert("preset".into(), JsonValue::String("review".into()));
    let review = extract_tool_payload(&call_tool(
        &mut server,
        4,
        "set_layout",
        JsonValue::Object(review_args),
    )?)?;
    assert_eq!(
        review.get("sidebar").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        review.get("tickets").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        review.get("artifact").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut focus_args = BTreeMap::new();
    focus_args.insert("preset".into(), JsonValue::String("focus".into()));
    let focus = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "set_layout",
        JsonValue::Object(focus_args),
    )?)?;
    assert_eq!(
        focus.get("preset").and_then(JsonValue::as_str),
        Some("focus")
    );
    assert_eq!(
        focus.get("sidebar").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        focus.get("tickets").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        focus.get("artifact").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut default_args = BTreeMap::new();
    default_args.insert("preset".into(), JsonValue::String("default".into()));
    let default_layout = extract_tool_payload(&call_tool(
        &mut server,
        6,
        "set_layout",
        JsonValue::Object(default_args),
    )?)?;
    assert_eq!(
        default_layout.get("sidebar").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        default_layout.get("tickets").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        default_layout.get("artifact").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut both_args = BTreeMap::new();
    both_args.insert("tickets".into(), JsonValue::Bool(true));
    both_args.insert("artifact".into(), JsonValue::Bool(true));
    let both = extract_tool_payload(&call_tool(
        &mut server,
        7,
        "set_layout",
        JsonValue::Object(both_args),
    )?)?;
    assert_eq!(
        both.get("tickets").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        both.get("artifact").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut wasm_args = BTreeMap::new();
    wasm_args.insert("id".into(), JsonValue::String("drawer-viz".into()));
    wasm_args.insert(
        "path".into(),
        JsonValue::String(wasm_dir.to_string_lossy().into_owned()),
    );
    wasm_args.insert("open".into(), JsonValue::Bool(true));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        8,
        "register_wasm_panel",
        JsonValue::Object(wasm_args),
    )?)?;
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
    );
    assert!(
        !server
            .backend()
            .runtime()
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
    );
    Ok(())
}

#[test]
fn parse_terminal_key_name_covers_all_required_keys_and_rejects_invalid_names() -> TestResult {
    let expected_cases: &[(&str, &[u8], &[u8])] = &[
        ("ctrl-c", b"\x03", b"\x03"),
        ("CTRL-D", b"\x04", b"\x04"),
        ("ctrl-z", b"\x1a", b"\x1a"),
        ("ctrl-space", b"\x00", b"\x00"),
        ("alt-b", b"\x1bb", b"\x1bb"),
        ("alt-enter", b"\x1b\r", b"\x1b\r"),
        ("shift-enter", b"\n", b"\n"),
        ("alt-backspace", b"\x1b\x7f", b"\x1b\x7f"),
        ("f1", b"\x1bOP", b"\x1bOP"),
        ("ctrl-left", b"\x1b[1;5D", b"\x1b[1;5D"),
        ("escape", b"\x1b", b"\x1b"),
        ("esc", b"\x1b", b"\x1b"),
        ("tab", b"\t", b"\t"),
        ("shift-tab", b"\x1b[Z", b"\x1b[Z"),
        ("backtab", b"\x1b[Z", b"\x1b[Z"),
        ("enter", b"\r", b"\r"),
        ("return", b"\r", b"\r"),
        ("backspace", b"\x7f", b"\x7f"),
        ("up", b"\x1b[A", b"\x1bOA"),
        ("down", b"\x1b[B", b"\x1bOB"),
        ("left", b"\x1b[D", b"\x1bOD"),
        ("right", b"\x1b[C", b"\x1bOC"),
        ("home", b"\x1b[H", b"\x1bOH"),
        ("end", b"\x1b[F", b"\x1bOF"),
        ("page-up", b"\x1b[5~", b"\x1b[5~"),
        ("page-down", b"\x1b[6~", b"\x1b[6~"),
        ("space", b" ", b" "),
        ("delete", b"\x1b[3~", b"\x1b[3~"),
    ];

    for &(name, normal_bytes, app_bytes) in expected_cases {
        let parsed = parse_terminal_key_name(name)?;
        assert_eq!(
            encode_key_input(&parsed, false).as_deref(),
            Some(normal_bytes),
            "normal-mode encoding mismatch for key `{name}`"
        );
        assert_eq!(
            encode_key_input(&parsed, true).as_deref(),
            Some(app_bytes),
            "application-mode encoding mismatch for key `{name}`"
        );
    }

    for invalid in [
        "",
        "   ",
        "bogus",
        "ctrl-1",
        "cmd-q",
        "ctrl-",
        "meta-a",
        "ctrl-ctrl-c",
        "ctrl-enter",
        "alt-shift-enter",
        "ctrl-tab",
        "alt-tab",
        "shift-backtab",
        "ctrl-backspace",
        "shift-backspace",
        "ctrl-escape",
        "alt-escape",
        "shift-escape",
        "shift-space",
    ] {
        assert!(
            matches!(
                parse_terminal_key_name(invalid),
                Err(ControlError::InvalidParams { .. })
            ),
            "expected invalid key `{invalid}` to fail"
        );
    }
    Ok(())
}

#[test]
fn expanded_session_navigation_close_send_keys_read_terminal_and_quit_commands() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    let second = sim
        .runtime_mut()
        .spawn_local_session("second".into(), Some("/tmp/second".into()))?;
    let third = sim
        .runtime_mut()
        .spawn_local_session("third".into(), Some("/tmp/third".into()))?;
    assert_eq!(sim.runtime().controller().active_session_id(), Some(third));

    let mut default_server = McpServer::new(McpPolicy::with_orchestrate(false), sim);

    for denied_tool in ["close_session", "read_terminal", "quit"] {
        let resp = call_tool(
            &mut default_server,
            100,
            denied_tool,
            JsonValue::Object(BTreeMap::new()),
        )?;
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_CAPABILITY_DENIED),
            "expected default MCP policy to deny `{denied_tool}`"
        );
    }

    let mut index_focus = BTreeMap::new();
    index_focus.insert("index".into(), JsonValue::Integer(1));
    let focused_1 = extract_tool_payload(&call_tool(
        &mut default_server,
        1,
        "focus_session",
        JsonValue::Object(index_focus),
    )?)?;
    assert_eq!(
        focused_1
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        focused_1.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(default_server.backend().window_activation_count(), 1);

    let mut zero_index = BTreeMap::new();
    zero_index.insert("index".into(), JsonValue::Integer(0));
    assert!(matches!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(zero_index)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut both_targets = BTreeMap::new();
    both_targets.insert("session_id".into(), JsonValue::Integer(1));
    both_targets.insert("index".into(), JsonValue::Integer(1));
    assert!(matches!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(both_targets)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut oob_index = BTreeMap::new();
    oob_index.insert("index".into(), JsonValue::Integer(4));
    let oob_resp = call_tool(
        &mut default_server,
        2,
        "focus_session",
        JsonValue::Object(oob_index),
    )?;
    assert_eq!(
        oob_resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut cycle_next = BTreeMap::new();
    cycle_next.insert("direction".into(), JsonValue::String("next".into()));
    let next_resp = extract_tool_payload(&call_tool(
        &mut default_server,
        3,
        "cycle_session",
        JsonValue::Object(cycle_next),
    )?)?;
    assert_eq!(
        next_resp
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(second.raw())
    );
    assert_eq!(
        next_resp
            .get("session")
            .and_then(|s| s.get("title"))
            .and_then(JsonValue::as_str),
        Some("second")
    );
    assert_eq!(default_server.backend().window_activation_count(), 2);

    let mut cycle_prev = BTreeMap::new();
    cycle_prev.insert("direction".into(), JsonValue::String("prev".into()));
    cycle_prev.insert("activate".into(), JsonValue::Bool(false));
    let prev_resp = extract_tool_payload(&call_tool(
        &mut default_server,
        4,
        "cycle_session",
        JsonValue::Object(cycle_prev.clone()),
    )?)?;
    assert_eq!(
        prev_resp
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        prev_resp.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(default_server.backend().window_activation_count(), 2);

    let wrapped_prev = extract_tool_payload(&call_tool(
        &mut default_server,
        5,
        "cycle_session",
        JsonValue::Object(cycle_prev),
    )?)?;
    assert_eq!(
        wrapped_prev
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(third.raw())
    );

    let no_attn = extract_tool_payload(&call_tool(
        &mut default_server,
        6,
        "focus_next_attention",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        no_attn.get("focused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        no_attn.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(default_server.backend().window_activation_count(), 2);

    let mut sim_opt_in = SimControlServer::new_with_local_session()?;
    let worker_id = sim_opt_in
        .runtime_mut()
        .spawn_local_session("worker".into(), Some("/tmp/work".into()))?;
    sim_opt_in
        .runtime_mut()
        .session_backend_mut()
        .push_output(SessionId::new(1), b"hello-one\x07".to_vec())?;
    sim_opt_in
        .runtime_mut()
        .session_backend_mut()
        .push_output(worker_id, b"\x1b[?1hprompt> ready".to_vec())?;
    sim_opt_in.runtime_mut().pump_events_at(500)?;

    let mut opt_in = McpServer::new(McpPolicy::with_orchestrate(true), sim_opt_in);

    let attn_hit = extract_tool_payload(&call_tool(
        &mut opt_in,
        10,
        "focus_next_attention",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        attn_hit.get("focused").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        attn_hit
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        attn_hit.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(opt_in.backend().window_activation_count(), 1);

    let read_active = extract_tool_payload(&call_tool(
        &mut opt_in,
        11,
        "read_terminal",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        read_active.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        read_active.get("text").and_then(JsonValue::as_str),
        Some("hello-one")
    );
    assert_eq!(
        read_active.get("cols").and_then(JsonValue::as_u64),
        Some(80)
    );
    assert_eq!(
        read_active.get("rows").and_then(JsonValue::as_u64),
        Some(24)
    );

    let mut read_worker_args = BTreeMap::new();
    read_worker_args.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(worker_id.raw())?),
    );
    let read_worker = extract_tool_payload(&call_tool(
        &mut opt_in,
        12,
        "read_terminal",
        JsonValue::Object(read_worker_args),
    )?)?;
    assert_eq!(
        read_worker.get("text").and_then(JsonValue::as_str),
        Some("prompt> ready")
    );

    let mut key_only_args = BTreeMap::new();
    key_only_args.insert("key".into(), JsonValue::String("ctrl-c".into()));
    let key_sent = extract_tool_payload(&call_tool(
        &mut opt_in,
        13,
        "send_keys",
        JsonValue::Object(key_only_args),
    )?)?;
    assert_eq!(
        key_sent.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        key_sent.get("sent_bytes").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        opt_in
            .backend()
            .runtime()
            .session_backend()
            .written_input(SessionId::new(1)),
        Some(&b"\x03"[..])
    );

    let mut combo_args = BTreeMap::new();
    combo_args.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(worker_id.raw())?),
    );
    combo_args.insert("text".into(), JsonValue::String("ls".into()));
    combo_args.insert(
        "keys".into(),
        JsonValue::Array(vec![
            JsonValue::String("up".into()),
            JsonValue::String("tab".into()),
        ]),
    );
    combo_args.insert("enter".into(), JsonValue::Bool(true));
    let combo_sent = extract_tool_payload(&call_tool(
        &mut opt_in,
        14,
        "send_keys",
        JsonValue::Object(combo_args),
    )?)?;
    assert_eq!(
        combo_sent.get("sent_bytes").and_then(JsonValue::as_u64),
        Some(7)
    );
    assert_eq!(
        opt_in
            .backend()
            .runtime()
            .session_backend()
            .written_input(worker_id),
        Some(&b"ls\x1bOA\t\r"[..])
    );

    let mut both_key_and_keys = BTreeMap::new();
    both_key_and_keys.insert("key".into(), JsonValue::String("ctrl-c".into()));
    both_key_and_keys.insert(
        "keys".into(),
        JsonValue::Array(vec![JsonValue::String("escape".into())]),
    );
    assert!(matches!(
        ControlCommand::from_tool_call("send_keys", &JsonValue::Object(both_key_and_keys)),
        Err(ControlError::InvalidParams { .. })
    ));

    let closed_active = extract_tool_payload(&call_tool(
        &mut opt_in,
        15,
        "close_session",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        closed_active.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        closed_active.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        closed_active
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(worker_id.raw())
    );
    assert_eq!(
        closed_active
            .get("remaining_sessions")
            .and_then(JsonValue::as_u64),
        Some(1)
    );

    let quit_resp = extract_tool_payload(&call_tool(
        &mut opt_in,
        16,
        "quit",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        quit_resp.get("quitting").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(opt_in.backend().quit_requested());

    let ctl_cmd = ControlCommand::SendKeys {
        session_id: None,
        text: "echo ctl".into(),
        keys: vec!["escape".into()],
        enter: true,
        bracketed_paste: false,
    };
    let round_tripped =
        ControlCommand::from_tool_call(ctl_cmd.tool_name(), &ctl_cmd.to_wire_params())?;
    assert_eq!(round_tripped, ctl_cmd);

    let tools_line = encode_control_socket_request(20, &ctl_cmd);
    let ctl_line = encode_control_ctl_request(21, &ctl_cmd);
    let mut sim_wire = SimControlServer::new_with_local_session()?;
    let denied_tools = handle_control_socket_line_with_health(
        &tools_line,
        McpPolicy::with_orchestrate(false),
        || JsonValue::Object(BTreeMap::new()),
        |cmd| sim_wire.execute(cmd),
    );
    assert!(matches!(
        decode_control_socket_response(20, "send_keys", CapabilityTier::Orchestrate, &denied_tools),
        Err(ControlError::CapabilityDenied { .. })
    ));

    let allowed_ctl = handle_control_socket_line_with_health(
        &ctl_line,
        McpPolicy::default(),
        || JsonValue::Object(BTreeMap::new()),
        |cmd| sim_wire.execute(cmd),
    );
    let ctl_result =
        decode_control_socket_response(21, "send_keys", CapabilityTier::Orchestrate, &allowed_ctl)?;
    assert_eq!(
        ctl_result.get("sent_bytes").and_then(JsonValue::as_u64),
        Some(10)
    );
    assert_eq!(
        sim_wire
            .runtime()
            .session_backend()
            .written_input(SessionId::new(1)),
        Some(&b"echo ctl\x1b\r"[..])
    );

    let bad_ctl_line = r#"{"jsonrpc":"2.0","id":22,"method":"ctl/call","params":{"name":"cycle_session","arguments":{"direction":"sideways"}}}"#;
    let bad_ctl_resp = handle_control_socket_line_with_health(
        bad_ctl_line,
        McpPolicy::default(),
        || JsonValue::Object(BTreeMap::new()),
        |cmd| sim_wire.execute(cmd),
    );
    assert!(matches!(
        decode_control_socket_response(22, "cycle_session", CapabilityTier::Read, &bad_ctl_resp),
        Err(ControlError::InvalidParams { .. })
    ));

    let cycle_cmd = ControlCommand::CycleSession {
        direction: CycleDirection::Prev,
        activate: false,
    };
    assert_eq!(
        ControlCommand::from_tool_call(cycle_cmd.tool_name(), &cycle_cmd.to_wire_params())?,
        cycle_cmd
    );
    let focus_idx_cmd = ControlCommand::FocusSession {
        target: FocusTarget::Index(2),
        activate: true,
    };
    assert_eq!(
        ControlCommand::from_tool_call(focus_idx_cmd.tool_name(), &focus_idx_cmd.to_wire_params())?,
        focus_idx_cmd
    );
    let attn_cmd = ControlCommand::FocusNextAttention { activate: false };
    assert_eq!(
        ControlCommand::from_tool_call(attn_cmd.tool_name(), &attn_cmd.to_wire_params())?,
        attn_cmd
    );
    let close_cmd = ControlCommand::CloseSession { session_id: None };
    assert_eq!(
        ControlCommand::from_tool_call(close_cmd.tool_name(), &close_cmd.to_wire_params())?,
        close_cmd
    );
    let read_cmd = ControlCommand::ReadTerminal {
        session_id: Some(SessionId::new(2)),
        scrollback_lines: None,
        offset: None,
        format: owo_mux_core::TerminalOutputFormat::Plain,
        copy_to_clipboard: false,
    };
    assert_eq!(
        ControlCommand::from_tool_call(read_cmd.tool_name(), &read_cmd.to_wire_params())?,
        read_cmd
    );
    let quit_cmd = ControlCommand::Quit;
    assert_eq!(
        ControlCommand::from_tool_call(quit_cmd.tool_name(), &quit_cmd.to_wire_params())?,
        quit_cmd
    );

    let mut exact_upper = BTreeMap::new();
    exact_upper.insert("index".into(), JsonValue::Integer(3));
    assert!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(exact_upper)).is_ok()
    );

    let mut sim_bounds = SimControlServer::new_with_local_session()?;
    let second_b = sim_bounds
        .runtime_mut()
        .spawn_local_session("two".into(), None)?;
    assert_eq!(
        sim_bounds
            .execute(ControlCommand::FocusSession {
                target: FocusTarget::Index(2),
                activate: false,
            })?
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(second_b.raw())
    );
    let oob_err = sim_bounds.execute(ControlCommand::FocusSession {
        target: FocusTarget::Index(3),
        activate: false,
    });
    assert_eq!(
        oob_err,
        Err(ControlError::Core(CoreError::SessionIndexOutOfRange {
            index: 3,
            count: 2,
        }))
    );
    assert_eq!(
        sim_bounds.runtime().controller().active_session_id(),
        Some(second_b)
    );

    let bad_send = sim_bounds.execute(ControlCommand::SendKeys {
        session_id: Some(SessionId::new(1)),
        text: "must-not-write".into(),
        keys: vec!["ctrl-enter".into()],
        enter: true,
        bracketed_paste: false,
    });
    assert!(matches!(bad_send, Err(ControlError::InvalidParams { .. })));
    assert_eq!(
        sim_bounds
            .runtime()
            .session_backend()
            .written_input(SessionId::new(1)),
        Some(&b""[..])
    );

    let max_keys_ok: Vec<JsonValue> = (0..owo_mux_core::MAX_SEND_KEY_EVENTS)
        .map(|_| JsonValue::String("up".into()))
        .collect();
    let mut exact_keys_args = BTreeMap::new();
    exact_keys_args.insert("keys".into(), JsonValue::Array(max_keys_ok));
    assert!(
        ControlCommand::from_tool_call("send_keys", &JsonValue::Object(exact_keys_args)).is_ok()
    );

    let over_keys: Vec<JsonValue> = (0..=owo_mux_core::MAX_SEND_KEY_EVENTS)
        .map(|_| JsonValue::String("up".into()))
        .collect();
    let mut over_keys_args = BTreeMap::new();
    over_keys_args.insert("keys".into(), JsonValue::Array(over_keys));
    assert!(matches!(
        ControlCommand::from_tool_call("send_keys", &JsonValue::Object(over_keys_args)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut plus_id_args = BTreeMap::new();
    plus_id_args.insert("session_id".into(), JsonValue::String("+1".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("focus_session", &JsonValue::Object(plus_id_args)),
        Err(ControlError::InvalidParams { .. })
    ));

    let closed_explicit = sim_bounds.execute(ControlCommand::CloseSession {
        session_id: Some(second_b),
    })?;
    assert_eq!(
        closed_explicit
            .get("session_id")
            .and_then(JsonValue::as_u64),
        Some(second_b.raw())
    );
    assert_eq!(
        sim_bounds.execute(ControlCommand::CloseSession {
            session_id: Some(SessionId::new(999)),
        }),
        Err(ControlError::Core(CoreError::UnknownSession(
            SessionId::new(999)
        )))
    );
    assert_eq!(
        sim_bounds.execute(ControlCommand::ReadTerminal {
            session_id: Some(SessionId::new(999)),
            scrollback_lines: None,
            offset: None,
            format: owo_mux_core::TerminalOutputFormat::Plain,
            copy_to_clipboard: false,
        }),
        Err(ControlError::Core(CoreError::UnknownSession(
            SessionId::new(999)
        )))
    );

    let _ = sim_bounds.execute(ControlCommand::CloseSession { session_id: None })?;
    assert!(sim_bounds.runtime().controller().sessions().is_empty());
    assert!(matches!(
        sim_bounds.execute(ControlCommand::CycleSession {
            direction: CycleDirection::Next,
            activate: false,
        }),
        Err(ControlError::ExecutionFailed(_))
    ));
    assert!(matches!(
        sim_bounds.execute(ControlCommand::CloseSession { session_id: None }),
        Err(ControlError::ExecutionFailed(_))
    ));
    assert!(matches!(
        sim_bounds.execute(ControlCommand::SendKeys {
            session_id: None,
            text: "hi".into(),
            keys: Vec::new(),
            enter: false,
            bracketed_paste: false,
        }),
        Err(ControlError::ExecutionFailed(_))
    ));
    assert!(matches!(
        sim_bounds.execute(ControlCommand::ReadTerminal {
            session_id: None,
            scrollback_lines: None,
            offset: None,
            format: owo_mux_core::TerminalOutputFormat::Plain,
            copy_to_clipboard: false,
        }),
        Err(ControlError::ExecutionFailed(_))
    ));

    let non_ctl_line = r#"{"jsonrpc":"2.0","id":30,"method":"ctl/call","params":{"name":"nonexistent_ctl_tool","arguments":{}}}"#;
    let non_ctl_resp = handle_control_socket_line_with_health(
        non_ctl_line,
        McpPolicy::default(),
        || JsonValue::Object(BTreeMap::new()),
        |cmd| sim_bounds.execute(cmd),
    );
    assert!(matches!(
        decode_control_socket_response(
            30,
            "nonexistent_ctl_tool",
            CapabilityTier::Customize,
            &non_ctl_resp
        ),
        Err(ControlError::InvalidParams { .. })
    ));

    let method_not_found_line = r#"{"jsonrpc":"2.0","id":31,"error":{"code":-32601,"message":"unsupported control socket method `ctl/call`"}}"#;
    assert!(matches!(
        decode_control_socket_response(31, "activate", CapabilityTier::Read, method_not_found_line),
        Err(ControlError::MethodNotFound(_))
    ));
    Ok(())
}

#[test]
fn get_state_and_tier4_cockpit_commands_round_trip_and_execute_end_to_end() -> TestResult {
    let temp = TempFixtureDir::new("tier4-artifact")?;
    let demo_html = temp.path().join("demo.html");
    fs::write(&demo_html, "<!doctype html><h1>Demo</h1>")?;
    assert_eq!(tool_tier_by_name("get_state"), Some(CapabilityTier::Read));
    assert_eq!(
        tool_tier_by_name("get_keep_alive_status"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("focus_ticket"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("toggle_panel"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("reset_layout"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("toggle_keep_alive"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(tool_tier_by_name("set_keep_alive_popover"), None);
    assert_eq!(
        tool_tier_by_name("request_lid_sleep_approval"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("close_artifact"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("set_ticket_filter"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("open_ticket_launcher"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("select_launcher_host"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("select_launcher_agent"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("cancel_ticket_launcher"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("confirm_ticket_launcher"),
        Some(CapabilityTier::Orchestrate)
    );

    let round_trip_commands = vec![
        ControlCommand::GetState,
        ControlCommand::TogglePanel {
            slot: PanelSlot::Sidebar,
        },
        ControlCommand::ResetLayout,
        ControlCommand::GetKeepAliveStatus,
        ControlCommand::ToggleKeepAlive,
        ControlCommand::RequestLidSleepApproval,
        ControlCommand::CloseArtifact,
        ControlCommand::SetTicketFilter {
            filter: TicketFilter::Frontier,
        },
        ControlCommand::FocusTicket {
            ticket_id: TicketId::new("owo-workshop/owo-mux#37"),
            activate: false,
        },
        ControlCommand::OpenTicketLauncher {
            ticket_id: TicketId::new("owo-workshop/owo-mux#37"),
        },
        ControlCommand::SelectLauncherHost {
            host_id: HostId::new("devbox"),
        },
        ControlCommand::SelectLauncherAgent {
            agent: "claude".into(),
        },
        ControlCommand::ConfirmTicketLauncher,
        ControlCommand::CancelTicketLauncher,
    ];
    for cmd in round_trip_commands {
        let parsed = ControlCommand::from_tool_call(cmd.tool_name(), &cmd.to_wire_params())?;
        assert_eq!(parsed, cmd);
    }

    let mut bad_slot = BTreeMap::new();
    bad_slot.insert("slot".into(), JsonValue::String("bogus".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("toggle_panel", &JsonValue::Object(bad_slot)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut bad_popover = BTreeMap::new();
    bad_popover.insert("action".into(), JsonValue::String("close".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("set_keep_alive_popover", &JsonValue::Object(bad_popover)),
        Err(ControlError::UnknownTool(_))
    ));

    let mut bad_filter = BTreeMap::new();
    bad_filter.insert("filter".into(), JsonValue::String("stale".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("set_ticket_filter", &JsonValue::Object(bad_filter)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut bad_agent = BTreeMap::new();
    bad_agent.insert("agent".into(), JsonValue::String("claude --bad".into()));
    assert!(matches!(
        ControlCommand::from_tool_call("select_launcher_agent", &JsonValue::Object(bad_agent)),
        Err(ControlError::InvalidParams { .. })
    ));

    let mut sim = SimControlServer::new_with_local_session()?;
    sim.runtime_mut().register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    sim.set_host_connection_status(
        HostId::new("devbox"),
        HostConnectionStatus::Reconnecting {
            attempt: 3,
            last_error: Some("ssh reset".into()),
        },
    );
    sim.set_power_environment(PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    })?;
    sim.set_last_error(Some("sample transient error".into()));
    let mut blocked_ticket = sample_ticket(38, "Blocked follow-up")?;
    blocked_ticket.open_blocker_count = 1;
    sim.set_tickets(vec![
        sample_ticket(37, "Cockpit CLI parity")?,
        blocked_ticket,
    ]);
    sim.set_current_repo(Some(RepoSlug::parse("owo-workshop/owo-mux")?));

    let mut default_mcp = McpServer::new(McpPolicy::with_orchestrate(false), sim);
    let denied_confirm = call_tool(
        &mut default_mcp,
        1,
        "confirm_ticket_launcher",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        denied_confirm
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let state = extract_tool_payload(&call_tool(
        &mut default_mcp,
        2,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let hosts = state
        .get("hosts")
        .and_then(JsonValue::as_array)
        .ok_or("missing hosts array")?;
    assert_eq!(hosts.len(), 2);
    assert_eq!(
        hosts[0]
            .get("connection_status")
            .and_then(JsonValue::as_str),
        Some("local")
    );
    assert_eq!(
        hosts[1]
            .get("connection_status")
            .and_then(JsonValue::as_str),
        Some("reconnecting")
    );
    assert_eq!(
        hosts[1]
            .get("reconnect_attempt")
            .and_then(JsonValue::as_u64),
        Some(3)
    );
    assert_eq!(
        hosts[1].get("connection_error").and_then(JsonValue::as_str),
        Some("ssh reset")
    );
    assert_eq!(
        state.get("active_session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        state
            .get("layout")
            .and_then(|l| l.get("preset"))
            .and_then(JsonValue::as_str),
        Some("default")
    );
    assert_eq!(
        state
            .get("theme")
            .and_then(|t| t.get("preset"))
            .and_then(JsonValue::as_str),
        Some("midnight")
    );
    assert_eq!(
        state
            .get("keep_alive")
            .and_then(|k| k.get("enabled"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        state
            .get("artifact")
            .and_then(|a| a.get("open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        state
            .get("tickets")
            .and_then(|t| t.get("filter"))
            .and_then(JsonValue::as_str),
        Some("all")
    );
    assert_eq!(
        state
            .get("tickets")
            .and_then(|t| t.get("dispatch_launcher"))
            .and_then(|d| d.get("open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        state.get("last_error").and_then(JsonValue::as_str),
        Some("sample transient error")
    );

    let toggled_ka_off = extract_tool_payload(&call_tool(
        &mut default_mcp,
        3,
        "toggle_keep_alive",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        toggled_ka_off.get("enabled").and_then(JsonValue::as_bool),
        Some(false)
    );

    let toggled_ka = extract_tool_payload(&call_tool(
        &mut default_mcp,
        30,
        "toggle_keep_alive",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        toggled_ka.get("enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        toggled_ka
            .get("clamshell_behavior")
            .and_then(JsonValue::as_str),
        Some("apple_clamshell_supported")
    );

    let mut pop_open = BTreeMap::new();
    pop_open.insert("action".into(), JsonValue::String("open".into()));
    let pop_res = call_tool(
        &mut default_mcp,
        4,
        "set_keep_alive_popover",
        JsonValue::Object(pop_open),
    )?;
    assert!(pop_res.get("error").is_some());

    let ka_status = extract_tool_payload(&call_tool(
        &mut default_mcp,
        5,
        "get_keep_alive_status",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        ka_status.get("enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        ka_status.get("popover_open").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut toggle_sidebar = BTreeMap::new();
    toggle_sidebar.insert("slot".into(), JsonValue::String("sidebar".into()));
    let hide_sidebar_panel = call_tool(
        &mut default_mcp,
        6,
        "toggle_panel",
        JsonValue::Object(toggle_sidebar),
    )?;
    assert_eq!(
        hide_sidebar_panel
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut toggle_buddies = BTreeMap::new();
    toggle_buddies.insert("slot".into(), JsonValue::String("buddies".into()));
    let toggled_panel = extract_tool_payload(&call_tool(
        &mut default_mcp,
        60,
        "toggle_panel",
        JsonValue::Object(toggle_buddies),
    )?)?;
    assert_eq!(
        toggled_panel.get("visible").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        toggled_panel
            .get("layout")
            .and_then(|l| l.get("preset"))
            .and_then(JsonValue::as_str),
        Some("custom")
    );

    let reset = extract_tool_payload(&call_tool(
        &mut default_mcp,
        7,
        "reset_layout",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        reset.get("preset").and_then(JsonValue::as_str),
        Some("default")
    );
    assert_eq!(
        reset.get("sidebar").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut open_url = BTreeMap::new();
    open_url.insert(
        "target".into(),
        JsonValue::String(demo_html.to_string_lossy().into_owned()),
    );
    open_url.insert("title".into(), JsonValue::String("Demo".into()));
    let _ = extract_tool_payload(&call_tool(
        &mut default_mcp,
        8,
        "open_artifact",
        JsonValue::Object(open_url),
    )?)?;
    let state_with_art = extract_tool_payload(&call_tool(
        &mut default_mcp,
        9,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        state_with_art
            .get("artifact")
            .and_then(|a| a.get("open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        state_with_art
            .get("artifact")
            .and_then(|a| a.get("title"))
            .and_then(JsonValue::as_str),
        Some("Demo")
    );
    assert_eq!(
        state_with_art
            .get("keep_alive")
            .and_then(|k| k.get("popover_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(matches!(
        state_with_art.get("last_error"),
        Some(JsonValue::Null)
    ));

    let closed_art = extract_tool_payload(&call_tool(
        &mut default_mcp,
        10,
        "close_artifact",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        closed_art.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        closed_art
            .get("had_active_artifact")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut filter_frontier = BTreeMap::new();
    filter_frontier.insert("filter".into(), JsonValue::String("frontier".into()));
    let filtered = extract_tool_payload(&call_tool(
        &mut default_mcp,
        11,
        "set_ticket_filter",
        JsonValue::Object(filter_frontier),
    )?)?;
    assert_eq!(
        filtered.get("filter").and_then(JsonValue::as_str),
        Some("frontier")
    );
    assert_eq!(
        filtered
            .get("counts")
            .and_then(|c| c.get("frontier"))
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        filtered
            .get("counts")
            .and_then(|c| c.get("blocked"))
            .and_then(JsonValue::as_u64),
        Some(0)
    );

    for denied_req in [
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"open_ticket_launcher","arguments":{"ticket_id":"owo-workshop/owo-mux#37"}}}"#,
        r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"select_launcher_host","arguments":{"host_id":"devbox"}}}"#,
        r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"select_launcher_agent","arguments":{"agent":"claude"}}}"#,
        r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"confirm_ticket_launcher","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"cancel_ticket_launcher","arguments":{}}}"#,
    ] {
        let denied = call_mcp(&mut default_mcp, denied_req)?;
        assert_eq!(
            denied
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_CAPABILITY_DENIED),
            "default tier must deny launcher tool: {denied_req}"
        );
    }

    let mut sim_opt = SimControlServer::new_with_local_session()?;
    sim_opt.runtime_mut().register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    sim_opt.set_tickets(vec![sample_ticket(37, "Cockpit CLI parity")?]);
    let mut opt_in = McpServer::new(McpPolicy::with_orchestrate(true), sim_opt);

    let mut open_launcher = BTreeMap::new();
    open_launcher.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#37".into()),
    );
    let launched = extract_tool_payload(&call_tool(
        &mut opt_in,
        17,
        "open_ticket_launcher",
        JsonValue::Object(open_launcher),
    )?)?;
    assert_eq!(
        launched.get("open").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        launched.get("ticket_id").and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux#37")
    );

    let mut sel_host = BTreeMap::new();
    sel_host.insert("host_id".into(), JsonValue::String("devbox".into()));
    let hosted = extract_tool_payload(&call_tool(
        &mut opt_in,
        18,
        "select_launcher_host",
        JsonValue::Object(sel_host),
    )?)?;
    assert_eq!(
        hosted.get("host_id").and_then(JsonValue::as_str),
        Some("devbox")
    );

    let mut sel_agent = BTreeMap::new();
    sel_agent.insert("agent".into(), JsonValue::String("claude".into()));
    let agented = extract_tool_payload(&call_tool(
        &mut opt_in,
        19,
        "select_launcher_agent",
        JsonValue::Object(sel_agent),
    )?)?;
    assert_eq!(
        agented.get("agent").and_then(JsonValue::as_str),
        Some("claude")
    );

    let canceled = extract_tool_payload(&call_tool(
        &mut opt_in,
        20,
        "cancel_ticket_launcher",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        canceled.get("open").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        canceled.get("was_open").and_then(JsonValue::as_bool),
        Some(true)
    );

    assert!(matches!(
        opt_in
            .handle_json_line(
                r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"confirm_ticket_launcher","arguments":{}}}"#
            )
            .and_then(|line| parse_json(&line).ok())
            .and_then(|v| v.get("result")?.get("isError")?.as_bool()),
        Some(true)
    ));

    let mut open_l2 = BTreeMap::new();
    open_l2.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#37".into()),
    );
    let _ = extract_tool_payload(&call_tool(
        &mut opt_in,
        21,
        "open_ticket_launcher",
        JsonValue::Object(open_l2),
    )?)?;
    let confirmed = extract_tool_payload(&call_tool(
        &mut opt_in,
        22,
        "confirm_ticket_launcher",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let dispatched_session_id = confirmed
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id from confirm_ticket_launcher")?;
    assert_eq!(
        confirmed.get("ticket_id").and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux#37")
    );

    let mut focus_s1 = BTreeMap::new();
    focus_s1.insert("session_id".into(), JsonValue::Integer(1));
    focus_s1.insert("activate".into(), JsonValue::Bool(false));
    let _ = extract_tool_payload(&call_tool(
        &mut opt_in,
        23,
        "focus_session",
        JsonValue::Object(focus_s1),
    )?)?;

    let mut focus_t = BTreeMap::new();
    focus_t.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#37".into()),
    );
    focus_t.insert("activate".into(), JsonValue::Bool(false));
    let focused_ticket = extract_tool_payload(&call_tool(
        &mut opt_in,
        24,
        "focus_ticket",
        JsonValue::Object(focus_t),
    )?)?;
    assert_eq!(
        focused_ticket.get("focused").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        focused_ticket
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(dispatched_session_id)
    );
    assert_eq!(
        focused_ticket.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );

    Ok(())
}

#[test]
fn tier4_edge_cases_enforce_sidebar_popover_terminal_toggle_wasm_reload_closed_tickets_and_validation()
-> TestResult {
    assert!(matches!(
        owo_mux_core::validate_wasm_panel_id(""),
        Err(ControlError::InvalidParams { .. })
    ));

    let temp = TempFixtureDir::new("tier4-edge-cases")?;
    let wasm_dir = temp.path().join("edge-wasm");
    fs::create_dir_all(&wasm_dir)?;
    fs::write(
        wasm_dir.join("index.html"),
        "<!doctype html><body>Edge WASM</body>",
    )?;
    fs::write(wasm_dir.join("app.wasm"), SAMPLE_MINIMAL_WASM)?;
    let wasm_str = wasm_dir.to_string_lossy().into_owned();

    let mut sim = SimControlServer::new_with_local_session()?;
    let open_ticket = sample_ticket(40, "Open ticket")?;
    let mut closed_ticket = sample_ticket(41, "Closed ticket")?;
    closed_ticket.is_open = false;
    sim.set_tickets(vec![open_ticket, closed_ticket]);

    assert!(matches!(
        sim.execute(ControlCommand::TogglePanel {
            slot: PanelSlot::Terminal,
        }),
        Err(ControlError::Core(CoreError::BackendFailure { .. }))
    ));
    assert!(
        sim.runtime()
            .controller()
            .is_panel_visible(PanelSlot::Terminal)
    );

    assert!(matches!(
        sim.execute(ControlCommand::FocusTicket {
            ticket_id: TicketId::new("owo-workshop/owo-mux#40"),
            activate: false,
        }),
        Err(ControlError::Core(CoreError::UnknownTicket(_)))
    ));
    assert_eq!(
        sim.runtime().controller().active_session_id(),
        Some(SessionId::new(1))
    );

    assert_eq!(
        sim.execute(ControlCommand::TogglePanel {
            slot: PanelSlot::Sidebar,
        }),
        Err(ControlError::Core(CoreError::backend(
            "set panel visibility",
            "Left Sessions Sidebar cannot be hidden",
        )))
    );
    let _ = sim.execute(ControlCommand::ResetLayout)?;

    let live = sim.execute(ControlCommand::OpenArtifact {
        target: "https://example.com/live".into(),
        title: Some("Live Preview".into()),
    })?;
    assert_eq!(
        live.get("opened_in").and_then(JsonValue::as_str),
        Some("default_browser")
    );
    assert_eq!(
        live.get("url").and_then(JsonValue::as_str),
        Some("https://example.com/live")
    );
    let after_live = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        after_live
            .get("artifact")
            .and_then(|a| a.get("open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(matches!(
        sim.execute(ControlCommand::OpenArtifact {
            target: "javascript:alert(1)".into(),
            title: None,
        }),
        Err(ControlError::Artifact(
            ArtifactError::UnsupportedUrlScheme { .. }
        ))
    ));

    let reg = sim.execute(ControlCommand::RegisterWasmPanel {
        id: "edge-viz".into(),
        path: wasm_str,
        title: Some("Edge Viz".into()),
        open: false,
    })?;
    assert_eq!(reg.get("opened").and_then(JsonValue::as_bool), Some(false));
    let state_before_reload = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        state_before_reload
            .get("artifact")
            .and_then(|a| a.get("open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let reloaded = sim.execute(ControlCommand::ReloadPanel {
        panel_id: Some("edge-viz".into()),
    })?;
    assert_eq!(
        reloaded.get("revision").and_then(JsonValue::as_u64),
        Some(1)
    );
    let state_after_reload = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        state_after_reload
            .get("artifact")
            .and_then(|a| a.get("open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        state_after_reload
            .get("artifact")
            .and_then(|a| a.get("kind"))
            .and_then(JsonValue::as_str),
        Some("wasm_module_directory")
    );
    assert_eq!(
        state_after_reload
            .get("artifact")
            .and_then(|a| a.get("title"))
            .and_then(JsonValue::as_str),
        Some("Edge Viz")
    );
    assert_eq!(
        state_after_reload
            .get("artifact")
            .and_then(|a| a.get("active_wasm_panel_id"))
            .and_then(JsonValue::as_str),
        Some("edge-viz")
    );
    assert_eq!(
        state_after_reload
            .get("artifact")
            .and_then(|a| a.get("revision"))
            .and_then(JsonValue::as_u64),
        Some(1)
    );

    assert!(matches!(
        sim.execute(ControlCommand::SelectLauncherHost {
            host_id: HostId::new("local"),
        }),
        Err(ControlError::ExecutionFailed(_))
    ));
    assert!(matches!(
        sim.execute(ControlCommand::SelectLauncherAgent {
            agent: "claude".into(),
        }),
        Err(ControlError::ExecutionFailed(_))
    ));
    assert!(matches!(
        sim.execute(ControlCommand::OpenTicketLauncher {
            ticket_id: TicketId::new("owo-workshop/owo-mux#41"),
        }),
        Err(ControlError::Core(CoreError::UnknownTicket(_)))
    ));
    assert!(matches!(
        sim.execute(ControlCommand::DispatchTicket {
            ticket_id: TicketId::new("owo-workshop/owo-mux#41"),
            host_id: None,
            agent: None,
        }),
        Err(ControlError::Core(CoreError::UnknownTicket(_)))
    ));

    let _ = sim.execute(ControlCommand::DispatchTicket {
        ticket_id: TicketId::new("owo-workshop/owo-mux#40"),
        host_id: None,
        agent: None,
    })?;
    assert!(matches!(
        sim.execute(ControlCommand::OpenTicketLauncher {
            ticket_id: TicketId::new("owo-workshop/owo-mux#40"),
        }),
        Err(ControlError::ExecutionFailed(_))
    ));

    Ok(())
}

#[test]
fn tickets_state_snapshot_serializes_sync_phase_progress_repo_and_timestamp() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let initial = sim.execute(ControlCommand::GetState)?;
    let initial_tickets = initial
        .get("tickets")
        .ok_or("missing tickets object in get_state")?;
    assert_eq!(
        initial_tickets
            .get("sync_phase")
            .and_then(JsonValue::as_str),
        Some("idle")
    );
    assert_eq!(
        initial_tickets
            .get("sync_completed")
            .and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        initial_tickets
            .get("sync_total")
            .and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(initial_tickets.get("syncing_repo"), Some(&JsonValue::Null));
    assert_eq!(
        initial_tickets.get("last_synced_at_ms"),
        Some(&JsonValue::Null)
    );

    sim.set_tickets_sync_state(
        TicketSyncPhase::SyncingRepos {
            completed: 2,
            total: 4,
            current_repo: Some(repo.clone()),
        },
        Some(123_456),
    );
    let syncing = sim.execute(ControlCommand::GetState)?;
    let syncing_tickets = syncing
        .get("tickets")
        .ok_or("missing tickets object in get_state")?;
    assert_eq!(
        syncing_tickets
            .get("sync_phase")
            .and_then(JsonValue::as_str),
        Some("syncing_repos")
    );
    assert_eq!(
        syncing_tickets
            .get("sync_completed")
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        syncing_tickets
            .get("sync_total")
            .and_then(JsonValue::as_u64),
        Some(4)
    );
    assert_eq!(
        syncing_tickets
            .get("syncing_repo")
            .and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux")
    );
    assert_eq!(
        syncing_tickets
            .get("last_synced_at_ms")
            .and_then(JsonValue::as_u64),
        Some(123_456)
    );
    assert_eq!(
        syncing_tickets.get("loading").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        syncing_tickets
            .get("refresh_in_flight")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    sim.set_tickets_sync_state(TicketSyncPhase::SyncingRepo { repo }, Some(123_999));
    let single = sim.execute(ControlCommand::SetTicketFilter {
        filter: TicketFilter::AllWatchedRepos,
    })?;
    assert_eq!(
        single.get("sync_phase").and_then(JsonValue::as_str),
        Some("syncing_repo")
    );
    assert_eq!(
        single.get("sync_completed").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        single.get("sync_total").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        single.get("syncing_repo").and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux")
    );
    assert_eq!(
        single.get("last_synced_at_ms").and_then(JsonValue::as_u64),
        Some(123_999)
    );
    assert_eq!(
        single.get("loading").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        single.get("refresh_in_flight").and_then(JsonValue::as_bool),
        Some(false)
    );

    Ok(())
}

#[test]
fn get_state_exposes_tmux_hosts_synced_readiness_flag() -> Result<(), Box<dyn std::error::Error>> {
    let mut sim = SimControlServer::new_with_local_session()?;
    let default_state = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        default_state
            .get("tmux_hosts_synced")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    sim.set_tmux_hosts_synced(false);
    let syncing_state = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        syncing_state
            .get("tmux_hosts_synced")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    sim.set_tmux_hosts_synced(true);
    let synced_state = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        synced_state
            .get("tmux_hosts_synced")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    Ok(())
}

#[test]
fn settings_tools_read_and_update_all_preferences_including_apply_to_all() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let session_id = sim
        .runtime()
        .controller()
        .active_session_id()
        .ok_or("missing active session")?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(false), sim);

    assert_eq!(
        tool_tier_by_name("get_settings"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("update_settings"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("navigate_ui"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("capture_screenshot"),
        Some(CapabilityTier::Orchestrate)
    );

    let initial_resp = call_tool(
        &mut server,
        10,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?;
    let initial = extract_tool_payload(&initial_resp)?;
    assert_eq!(
        initial.get("theme_preset").and_then(JsonValue::as_str),
        Some("midnight")
    );
    assert_eq!(initial.get("attention_color"), Some(&JsonValue::Null));
    assert_eq!(
        initial.get("icon_pack").and_then(JsonValue::as_str),
        Some("owo_standard")
    );
    assert_eq!(
        initial
            .get("show_inline_buddies")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        initial
            .get("default_sidebar_mode")
            .and_then(JsonValue::as_str),
        Some("expanded")
    );
    assert_eq!(
        initial
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_u64),
        Some(13)
    );
    assert_eq!(
        initial.get("ambient_visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        initial.get("ambient_preset").and_then(JsonValue::as_str),
        Some("harmonic_ribbons")
    );
    assert_eq!(
        initial
            .get("dangerously_skip_permissions")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut sprite_args = BTreeMap::new();
    sprite_args.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(session_id.raw())?),
    );
    sprite_args.insert("species".into(), JsonValue::String("owo_bot".into()));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        11,
        "set_buddy_species",
        JsonValue::Object(sprite_args),
    )?)?;

    let mut update_args = BTreeMap::new();
    update_args.insert(
        "theme_preset".into(),
        JsonValue::String("monochrome_dark".into()),
    );
    update_args.insert("attention_color".into(), JsonValue::String("cyan".into()));
    update_args.insert("icon_pack".into(), JsonValue::String("standard".into()));
    update_args.insert("apply_to_all".into(), JsonValue::Bool(true));
    update_args.insert("show_inline_buddies".into(), JsonValue::Bool(false));
    update_args.insert(
        "default_sidebar_mode".into(),
        JsonValue::String("condensed".into()),
    );
    update_args.insert("terminal_font_size_px".into(), JsonValue::Integer(18));
    update_args.insert("ambient_visible".into(), JsonValue::Bool(true));
    update_args.insert(
        "ambient_preset".into(),
        JsonValue::String("lava_flow".into()),
    );

    let updated = extract_tool_payload(&call_tool(
        &mut server,
        12,
        "update_settings",
        JsonValue::Object(update_args),
    )?)?;
    assert_eq!(
        updated.get("theme_preset").and_then(JsonValue::as_str),
        Some("monochrome_dark")
    );
    assert_eq!(
        updated.get("attention_color").and_then(JsonValue::as_str),
        Some("#22D3EE")
    );
    assert_eq!(
        updated
            .get("effective_attention_color")
            .and_then(JsonValue::as_str),
        Some("#22D3EE")
    );
    assert_eq!(
        updated.get("icon_pack").and_then(JsonValue::as_str),
        Some("owo_standard")
    );
    assert_eq!(
        updated
            .get("session_override_count")
            .and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        updated
            .get("show_inline_buddies")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        updated
            .get("default_sidebar_mode")
            .and_then(JsonValue::as_str),
        Some("condensed")
    );
    assert_eq!(
        updated
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_u64),
        Some(18)
    );
    assert_eq!(
        updated.get("ambient_visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        updated.get("ambient_preset").and_then(JsonValue::as_str),
        Some("precision_oscilloscope")
    );

    let mut aquarium_args = BTreeMap::new();
    aquarium_args.insert("ambient_visible".into(), JsonValue::Bool(false));
    aquarium_args.insert(
        "ambient_preset".into(),
        JsonValue::String("aquarium".into()),
    );
    let aquarium_updated = extract_tool_payload(&call_tool(
        &mut server,
        112,
        "update_settings",
        JsonValue::Object(aquarium_args),
    )?)?;
    assert_eq!(
        aquarium_updated
            .get("ambient_visible")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        aquarium_updated
            .get("ambient_preset")
            .and_then(JsonValue::as_str),
        Some("architectural_horizon")
    );

    let mut space_args = BTreeMap::new();
    space_args.insert("ambient_visible".into(), JsonValue::Bool(true));
    space_args.insert("ambient_preset".into(), JsonValue::String("Space".into()));
    let space_updated = extract_tool_payload(&call_tool(
        &mut server,
        113,
        "update_settings",
        JsonValue::Object(space_args),
    )?)?;
    assert_eq!(
        space_updated
            .get("ambient_visible")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        space_updated
            .get("ambient_preset")
            .and_then(JsonValue::as_str),
        Some("watchmaker_orbital_arcs")
    );

    let mut assembly_args = BTreeMap::new();
    assembly_args.insert("ambient_visible".into(), JsonValue::Bool(true));
    assembly_args.insert(
        "ambient_preset".into(),
        JsonValue::String("Assembly Line".into()),
    );
    let assembly_updated = extract_tool_payload(&call_tool(
        &mut server,
        1135,
        "update_settings",
        JsonValue::Object(assembly_args),
    )?)?;
    assert_eq!(
        assembly_updated
            .get("ambient_visible")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        assembly_updated
            .get("ambient_preset")
            .and_then(JsonValue::as_str),
        Some("harmonic_ribbons")
    );

    let mut bad_ambient_args = BTreeMap::new();
    bad_ambient_args.insert(
        "ambient_preset".into(),
        JsonValue::String("invalid_style".into()),
    );
    let bad_ambient_resp = call_tool(
        &mut server,
        114,
        "update_settings",
        JsonValue::Object(bad_ambient_args),
    )?;
    assert_eq!(
        bad_ambient_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );
    let bad_ambient_msg = bad_ambient_resp
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(bad_ambient_msg.contains("harmonic_ribbons"));
    assert!(bad_ambient_msg.contains("topographic_isolines"));
    assert!(bad_ambient_msg.contains("constellation_telemetry"));
    assert!(bad_ambient_msg.contains("precision_oscilloscope"));
    assert!(bad_ambient_msg.contains("architectural_horizon"));
    assert!(bad_ambient_msg.contains("watchmaker_orbital_arcs"));

    let mut dungeon_args = BTreeMap::new();
    dungeon_args.insert(
        "ambient_preset".into(),
        JsonValue::String("torchlit-dungeon".into()),
    );
    let dungeon_updated = extract_tool_payload(&call_tool(
        &mut server,
        1141,
        "update_settings",
        JsonValue::Object(dungeon_args),
    )?)?;
    assert_eq!(
        dungeon_updated
            .get("ambient_preset")
            .and_then(JsonValue::as_str),
        Some("constellation_telemetry")
    );
    let dungeon_ambients = extract_tool_payload(&call_tool(
        &mut server,
        1142,
        "list_ambients",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let built_in_ambients = dungeon_ambients
        .get("built_in")
        .and_then(JsonValue::as_array)
        .ok_or("expected built_in array")?;
    assert_eq!(built_in_ambients.len(), 6);
    let has_constellation = built_in_ambients.iter().any(|item| {
        item.get("id").and_then(JsonValue::as_str) == Some("constellation_telemetry")
            && item.get("label").and_then(JsonValue::as_str) == Some("Constellation Telemetry")
            && item.get("active").and_then(JsonValue::as_bool) == Some(true)
    });
    assert!(
        has_constellation,
        "list_ambients should expose active Constellation Telemetry built-in preset"
    );

    let mut restore_assembly_args = BTreeMap::new();
    restore_assembly_args.insert(
        "ambient_preset".into(),
        JsonValue::String("assembly_line".into()),
    );
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        1143,
        "update_settings",
        JsonValue::Object(restore_assembly_args),
    )?)?;

    let unchanged_ambient = extract_tool_payload(&call_tool(
        &mut server,
        1140,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        unchanged_ambient
            .get("ambient_visible")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        unchanged_ambient
            .get("ambient_preset")
            .and_then(JsonValue::as_str),
        Some("harmonic_ribbons")
    );

    let mut restore_lava_args = BTreeMap::new();
    restore_lava_args.insert(
        "ambient_preset".into(),
        JsonValue::String("lava_flow".into()),
    );
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        115,
        "update_settings",
        JsonValue::Object(restore_lava_args),
    )?)?;
    assert_eq!(
        updated
            .get("dangerously_skip_permissions")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        updated
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut toggle_confirm_args = BTreeMap::new();
    toggle_confirm_args.insert("confirm_close_session".into(), JsonValue::Bool(false));
    let confirm_disabled = extract_tool_payload(&call_tool(
        &mut server,
        118,
        "update_settings",
        JsonValue::Object(toggle_confirm_args),
    )?)?;
    assert_eq!(
        confirm_disabled
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut reenable_confirm_args = BTreeMap::new();
    reenable_confirm_args.insert("confirm_close_session".into(), JsonValue::Bool(true));
    let confirm_enabled = extract_tool_payload(&call_tool(
        &mut server,
        119,
        "update_settings",
        JsonValue::Object(reenable_confirm_args),
    )?)?;
    assert_eq!(
        confirm_enabled
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let read_back = extract_tool_payload(&call_tool(
        &mut server,
        1190,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        read_back
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut bad_confirm_args = BTreeMap::new();
    bad_confirm_args.insert(
        "confirm_close_session".into(),
        JsonValue::String("yes".into()),
    );
    let bad_confirm_resp = call_tool(
        &mut server,
        1191,
        "update_settings",
        JsonValue::Object(bad_confirm_args),
    )?;
    assert_eq!(
        bad_confirm_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );
    let unchanged_after_bad = extract_tool_payload(&call_tool(
        &mut server,
        1192,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        unchanged_after_bad
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut deny_skip_args = BTreeMap::new();
    deny_skip_args.insert("dangerously_skip_permissions".into(), JsonValue::Bool(true));
    let deny_resp = call_tool(
        &mut server,
        120,
        "update_settings",
        JsonValue::Object(deny_skip_args.clone()),
    )?;
    assert_eq!(
        deny_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let mut orchestrate_server = McpServer::new(
        McpPolicy::with_orchestrate(true),
        SimControlServer::new_with_local_session()?,
    );
    let enabled_skip = extract_tool_payload(&call_tool(
        &mut orchestrate_server,
        121,
        "update_settings",
        JsonValue::Object(deny_skip_args),
    )?)?;
    assert_eq!(
        enabled_skip
            .get("dangerously_skip_permissions")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let mut create_agent_args = BTreeMap::new();
    create_agent_args.insert("program".into(), JsonValue::String("claude".into()));
    create_agent_args.insert(
        "args".into(),
        JsonValue::Array(vec![JsonValue::String("hello".into())]),
    );
    let created_agent = extract_tool_payload(&call_tool(
        &mut orchestrate_server,
        122,
        "create_session",
        JsonValue::Object(create_agent_args),
    )?)?;
    let created_id = SessionId::new(
        created_agent
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing session_id")?,
    );
    assert_eq!(
        orchestrate_server
            .backend()
            .runtime()
            .session_backend()
            .spawn_config(created_id)
            .map(|cfg| cfg.args.as_slice()),
        Some(
            &[
                "--dangerously-skip-permissions".to_string(),
                "hello".to_string()
            ][..]
        )
    );

    let mut disable_skip_args = BTreeMap::new();
    disable_skip_args.insert(
        "dangerously_skip_permissions".into(),
        JsonValue::Bool(false),
    );
    let disabled_skip = extract_tool_payload(&call_tool(
        &mut orchestrate_server,
        123,
        "update_settings",
        JsonValue::Object(disable_skip_args),
    )?)?;
    assert_eq!(
        disabled_skip
            .get("dangerously_skip_permissions")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        disabled_skip
            .get("confirm_close_session")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut close_args = BTreeMap::new();
    close_args.insert(
        "session_id".into(),
        JsonValue::Integer(i64::try_from(created_id.raw())?),
    );
    let closed_directly = extract_tool_payload(&call_tool(
        &mut orchestrate_server,
        124,
        "close_session",
        JsonValue::Object(close_args),
    )?)?;
    assert_eq!(
        closed_directly.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut reset_attention = BTreeMap::new();
    reset_attention.insert(
        "theme_preset".into(),
        JsonValue::String("monochrome_light".into()),
    );
    reset_attention.insert(
        "attention_color".into(),
        JsonValue::String("default".into()),
    );
    reset_attention.insert("terminal_font_size_px".into(), JsonValue::Float(14.0));
    let cleared = extract_tool_payload(&call_tool(
        &mut server,
        13,
        "update_settings",
        JsonValue::Object(reset_attention),
    )?)?;
    assert_eq!(
        cleared.get("theme_preset").and_then(JsonValue::as_str),
        Some("monochrome_light")
    );
    assert_eq!(cleared.get("attention_color"), Some(&JsonValue::Null));
    assert_eq!(
        cleared
            .get("effective_attention_color")
            .and_then(JsonValue::as_str),
        Some("#92400E")
    );
    assert_eq!(
        cleared
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_u64),
        Some(14)
    );
    assert_eq!(
        cleared
            .get("dangerously_skip_permissions")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let empty_err = call_tool(
        &mut server,
        14,
        "update_settings",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        empty_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut bad_font = BTreeMap::new();
    bad_font.insert("terminal_font_size_px".into(), JsonValue::Integer(40));
    let bad_font_err = call_tool(
        &mut server,
        15,
        "update_settings",
        JsonValue::Object(bad_font),
    )?;
    assert_eq!(
        bad_font_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn navigate_ui_controls_every_overlay_and_get_state_exposes_ui_and_windows() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    sim.set_tickets(vec![sample_ticket(137, "Agent UI control")?]);
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    fn call_nav<S: ControlServer>(
        server: &mut McpServer<S>,
        id: i64,
        target: &str,
        action: &str,
        extra: &[(&str, JsonValue)],
    ) -> Result<JsonValue, Box<dyn std::error::Error>> {
        let mut args = BTreeMap::new();
        args.insert("target".into(), JsonValue::String(target.into()));
        args.insert("action".into(), JsonValue::String(action.into()));
        for (k, v) in extra {
            args.insert((*k).into(), v.clone());
        }
        extract_tool_payload(&call_tool(
            server,
            id,
            "navigate_ui",
            JsonValue::Object(args),
        )?)
    }

    let settings_open = call_nav(&mut server, 20, "settings", "open", &[])?;
    assert_eq!(
        settings_open
            .get("ui")
            .and_then(|u| u.get("settings_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        settings_open
            .get("windows")
            .and_then(|w| w.get("settings_window_id"))
            .and_then(JsonValue::as_u64)
            .is_some()
    );

    let kanban_open = call_nav(&mut server, 21, "kanban", "open", &[])?;
    assert_eq!(
        kanban_open
            .get("ui")
            .and_then(|u| u.get("kanban_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let detail_open = call_nav(
        &mut server,
        22,
        "ticket_detail",
        "open",
        &[(
            "ticket_id",
            JsonValue::String("owo-workshop/owo-mux#137".into()),
        )],
    )?;
    assert_eq!(
        detail_open
            .get("ui")
            .and_then(|u| u.get("kanban_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        detail_open
            .get("ui")
            .and_then(|u| u.get("ticket_detail_id"))
            .and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux#137")
    );

    let kanban_closed = call_nav(&mut server, 220, "kanban", "close", &[])?;
    assert_eq!(
        kanban_closed
            .get("ui")
            .and_then(|u| u.get("kanban_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        kanban_closed
            .get("ui")
            .and_then(|u| u.get("ticket_detail_id")),
        Some(&JsonValue::Null)
    );

    let palette_open = call_nav(
        &mut server,
        23,
        "command_palette",
        "open",
        &[("query", JsonValue::String(">theme".into()))],
    )?;
    assert_eq!(
        palette_open
            .get("ui")
            .and_then(|u| u.get("command_palette_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let icon_open = call_nav(&mut server, 24, "icon_picker", "open", &[])?;
    assert_eq!(
        icon_open
            .get("ui")
            .and_then(|u| u.get("icon_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let ambient_open = call_nav(&mut server, 25, "ambient_picker", "open", &[])?;
    assert_eq!(
        ambient_open
            .get("ui")
            .and_then(|u| u.get("ambient_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let ambient_closed = call_nav(&mut server, 250, "ambient_picker", "close", &[])?;
    assert_eq!(
        ambient_closed
            .get("ui")
            .and_then(|u| u.get("ambient_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let sidebar_condensed = call_nav(&mut server, 26, "sidebar_mode", "condensed", &[])?;
    assert_eq!(
        sidebar_condensed
            .get("ui")
            .and_then(|u| u.get("sidebar_mode"))
            .and_then(JsonValue::as_str),
        Some("condensed")
    );

    let right_artifacts = call_nav(&mut server, 27, "right_tab", "artifacts", &[])?;
    assert_eq!(
        right_artifacts
            .get("ui")
            .and_then(|u| u.get("right_tab"))
            .and_then(JsonValue::as_str),
        Some("artifacts")
    );

    let state = extract_tool_payload(&call_tool(
        &mut server,
        28,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert!(
        state
            .get("settings")
            .and_then(JsonValue::as_object)
            .is_some()
    );
    assert_eq!(
        state
            .get("ui")
            .and_then(|u| u.get("sidebar_mode"))
            .and_then(JsonValue::as_str),
        Some("condensed")
    );
    assert_eq!(
        state
            .get("ui")
            .and_then(|u| u.get("right_tab"))
            .and_then(JsonValue::as_str),
        Some("artifacts")
    );
    assert!(
        state
            .get("windows")
            .and_then(|w| w.get("main_window_id"))
            .and_then(JsonValue::as_u64)
            .is_some()
    );
    assert!(
        state
            .get("windows")
            .and_then(|w| w.get("settings_window_id"))
            .and_then(JsonValue::as_u64)
            .is_some()
    );

    let settings_closed = call_nav(&mut server, 29, "settings", "close", &[])?;
    assert_eq!(
        settings_closed
            .get("ui")
            .and_then(|u| u.get("settings_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        settings_closed
            .get("windows")
            .and_then(|w| w.get("settings_window_id")),
        Some(&JsonValue::Null)
    );

    let mut missing_ticket = BTreeMap::new();
    missing_ticket.insert("target".into(), JsonValue::String("ticket_detail".into()));
    missing_ticket.insert("action".into(), JsonValue::String("open".into()));
    let missing_err = call_tool(
        &mut server,
        30,
        "navigate_ui",
        JsonValue::Object(missing_ticket),
    )?;
    assert_eq!(
        missing_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn navigate_ui_supports_session_tracker_and_runbook_popover_round_trip() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    let mut runbook_ticket = sample_ticket(243, "Sim harness seam")?;
    runbook_ticket.labels = vec![
        "ready-for-agent".into(),
        "runbook:08-sign-off".into(),
        "deploy".into(),
    ];
    let plain_ticket = sample_ticket(244, "Plain ticket without runbook label")?;
    sim.set_tickets(vec![runbook_ticket, plain_ticket]);
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let mut open_tracker_args = BTreeMap::new();
    open_tracker_args.insert("target".into(), JsonValue::String("session_tracker".into()));
    open_tracker_args.insert("action".into(), JsonValue::String("open".into()));
    let open_tracker_cmd = ControlCommand::from_tool_call(
        "navigate_ui",
        &JsonValue::Object(open_tracker_args.clone()),
    )?;
    assert_eq!(
        open_tracker_cmd,
        ControlCommand::NavigateUi {
            target: owo_mux_core::UiNavigationTarget::SessionTracker { open: true },
        }
    );
    let tracker_wire = encode_control_ctl_request(100, &open_tracker_cmd);
    assert!(tracker_wire.contains("\"target\":\"session_tracker\""));
    assert!(tracker_wire.contains("\"action\":\"open\""));

    let tracker_opened = extract_tool_payload(&call_tool(
        &mut server,
        101,
        "navigate_ui",
        JsonValue::Object(open_tracker_args),
    )?)?;
    assert_eq!(
        tracker_opened
            .get("ui")
            .and_then(|ui| ui.get("session_tracker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut close_tracker_args = BTreeMap::new();
    close_tracker_args.insert("target".into(), JsonValue::String("session_tracker".into()));
    close_tracker_args.insert("action".into(), JsonValue::String("close".into()));
    let tracker_closed = extract_tool_payload(&call_tool(
        &mut server,
        102,
        "navigate_ui",
        JsonValue::Object(close_tracker_args),
    )?)?;
    assert_eq!(
        tracker_closed
            .get("ui")
            .and_then(|ui| ui.get("session_tracker_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut open_popover_args = BTreeMap::new();
    open_popover_args.insert("target".into(), JsonValue::String("runbook_popover".into()));
    open_popover_args.insert("action".into(), JsonValue::String("open".into()));
    open_popover_args.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#243".into()),
    );
    let open_popover_cmd = ControlCommand::from_tool_call(
        "navigate_ui",
        &JsonValue::Object(open_popover_args.clone()),
    )?;
    assert_eq!(
        open_popover_cmd,
        ControlCommand::NavigateUi {
            target: owo_mux_core::UiNavigationTarget::RunbookPopover {
                open: true,
                ticket_id: Some(TicketId::new("owo-workshop/owo-mux#243")),
            },
        }
    );
    let popover_wire = encode_control_ctl_request(102, &open_popover_cmd);
    assert!(popover_wire.contains("\"target\":\"runbook_popover\""));
    assert!(popover_wire.contains("\"ticket_id\":\"owo-workshop/owo-mux#243\""));

    let popover_opened = extract_tool_payload(&call_tool(
        &mut server,
        103,
        "navigate_ui",
        JsonValue::Object(open_popover_args),
    )?)?;
    assert_eq!(
        popover_opened
            .get("ui")
            .and_then(|ui| ui.get("runbook_popover_ticket_id"))
            .and_then(JsonValue::as_str),
        Some("owo-workshop/owo-mux#243")
    );

    let mut close_popover_args = BTreeMap::new();
    close_popover_args.insert("target".into(), JsonValue::String("runbook_popover".into()));
    close_popover_args.insert("action".into(), JsonValue::String("close".into()));
    let popover_closed = extract_tool_payload(&call_tool(
        &mut server,
        104,
        "navigate_ui",
        JsonValue::Object(close_popover_args),
    )?)?;
    assert_eq!(
        popover_closed
            .get("ui")
            .and_then(|ui| ui.get("runbook_popover_ticket_id")),
        Some(&JsonValue::Null)
    );

    let mut no_runbook_args = BTreeMap::new();
    no_runbook_args.insert("target".into(), JsonValue::String("runbook_popover".into()));
    no_runbook_args.insert("action".into(), JsonValue::String("open".into()));
    no_runbook_args.insert(
        "ticket_id".into(),
        JsonValue::String("owo-workshop/owo-mux#244".into()),
    );
    let no_runbook_err = call_tool(
        &mut server,
        105,
        "navigate_ui",
        JsonValue::Object(no_runbook_args),
    )?;
    assert_eq!(
        no_runbook_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut missing_ticket_args = BTreeMap::new();
    missing_ticket_args.insert("target".into(), JsonValue::String("runbook_popover".into()));
    missing_ticket_args.insert("action".into(), JsonValue::String("open".into()));
    let missing_ticket_err = call_tool(
        &mut server,
        106,
        "navigate_ui",
        JsonValue::Object(missing_ticket_args),
    )?;
    assert_eq!(
        missing_ticket_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn capture_screenshot_enforces_orchestrate_policy_and_window_validation() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut default_server = McpServer::new(McpPolicy::with_orchestrate(false), sim);

    let denied = call_tool(
        &mut default_server,
        40,
        "capture_screenshot",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        denied
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let sim_opt_in = SimControlServer::new_with_local_session()?;
    let mut opt_in_server = McpServer::new(McpPolicy::with_orchestrate(true), sim_opt_in);
    let main_shot = extract_tool_payload(&call_tool(
        &mut opt_in_server,
        41,
        "capture_screenshot",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        main_shot.get("window").and_then(JsonValue::as_str),
        Some("main")
    );
    assert!(
        main_shot
            .get("window_id")
            .and_then(JsonValue::as_u64)
            .is_some()
    );

    let mut closed_settings = BTreeMap::new();
    closed_settings.insert("window".into(), JsonValue::String("settings".into()));
    let closed_resp = call_tool(
        &mut opt_in_server,
        42,
        "capture_screenshot",
        JsonValue::Object(closed_settings),
    )?;
    assert_eq!(
        closed_resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut auto_open = BTreeMap::new();
    auto_open.insert("window".into(), JsonValue::String("settings".into()));
    auto_open.insert("open".into(), JsonValue::Bool(true));
    let opened_shot = extract_tool_payload(&call_tool(
        &mut opt_in_server,
        43,
        "capture_screenshot",
        JsonValue::Object(auto_open),
    )?)?;
    assert_eq!(
        opened_shot.get("window").and_then(JsonValue::as_str),
        Some("settings")
    );
    assert!(
        opened_shot
            .get("window_id")
            .and_then(JsonValue::as_u64)
            .is_some()
    );

    let mut bad_window = BTreeMap::new();
    bad_window.insert("window".into(), JsonValue::String("bogus".into()));
    let bad_resp = call_tool(
        &mut opt_in_server,
        44,
        "capture_screenshot",
        JsonValue::Object(bad_window),
    )?;
    assert_eq!(
        bad_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn notification_settings_and_toast_tools_enforce_customize_tier_and_round_trip() -> TestResult {
    assert_eq!(
        tool_tier_by_name("send_toast"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("dismiss_toasts"),
        Some(CapabilityTier::Customize)
    );

    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let initial = extract_tool_payload(&call_tool(
        &mut server,
        101,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let notif = initial
        .get("notifications")
        .and_then(JsonValue::as_object)
        .ok_or("missing notifications object in get_settings")?;
    assert_eq!(
        notif.get("toast_enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        notif.get("bell_enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        notif.get("auto_dismiss").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        notif.get("auto_dismiss_secs").and_then(JsonValue::as_u64),
        Some(6)
    );
    assert_eq!(
        notif
            .get("notify_on_attention")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        notif.get("notify_on_error").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        notif.get("notify_on_info").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(matches!(
        notif.get("toast_info_color"),
        Some(JsonValue::Null)
    ));

    let mut update_args = BTreeMap::new();
    update_args.insert("bell_enabled".into(), JsonValue::Bool(false));
    update_args.insert("auto_dismiss".into(), JsonValue::Bool(false));
    update_args.insert("auto_dismiss_secs".into(), JsonValue::Integer(12));
    update_args.insert("notify_on_error".into(), JsonValue::Bool(true));
    update_args.insert(
        "toast_info_color".into(),
        JsonValue::String("#38BDF8".into()),
    );
    update_args.insert(
        "toast_attention_color".into(),
        JsonValue::String("amber".into()),
    );
    update_args.insert(
        "toast_error_color".into(),
        JsonValue::String("#EF4444".into()),
    );
    update_args.insert(
        "toast_success_color".into(),
        JsonValue::String("#10B981".into()),
    );
    let updated = extract_tool_payload(&call_tool(
        &mut server,
        102,
        "update_settings",
        JsonValue::Object(update_args),
    )?)?;
    let updated_notif = updated
        .get("notifications")
        .and_then(JsonValue::as_object)
        .ok_or("missing notifications object after update_settings")?;
    assert_eq!(
        updated_notif
            .get("bell_enabled")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        updated_notif
            .get("auto_dismiss")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        updated_notif
            .get("auto_dismiss_secs")
            .and_then(JsonValue::as_u64),
        Some(12)
    );
    assert_eq!(
        updated_notif
            .get("toast_info_color")
            .and_then(JsonValue::as_str),
        Some("#38BDF8")
    );
    assert_eq!(
        updated_notif
            .get("toast_attention_color")
            .and_then(JsonValue::as_str),
        Some("#FBBF24")
    );

    let mut bad_secs = BTreeMap::new();
    bad_secs.insert("auto_dismiss_secs".into(), JsonValue::Integer(1));
    let bad_secs_resp = call_tool(
        &mut server,
        103,
        "update_settings",
        JsonValue::Object(bad_secs),
    )?;
    assert_eq!(
        bad_secs_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut bad_hex = BTreeMap::new();
    bad_hex.insert(
        "toast_error_color".into(),
        JsonValue::String("not-a-color".into()),
    );
    let bad_hex_resp = call_tool(
        &mut server,
        104,
        "update_settings",
        JsonValue::Object(bad_hex),
    )?;
    assert_eq!(
        bad_hex_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut reset_color = BTreeMap::new();
    reset_color.insert(
        "toast_info_color".into(),
        JsonValue::String("default".into()),
    );
    reset_color.insert("bell_enabled".into(), JsonValue::Bool(true));
    let reset_resp = extract_tool_payload(&call_tool(
        &mut server,
        105,
        "update_settings",
        JsonValue::Object(reset_color),
    )?)?;
    assert!(matches!(
        reset_resp
            .get("notifications")
            .and_then(|n| n.get("toast_info_color")),
        Some(JsonValue::Null)
    ));

    let mut send_err_args = BTreeMap::new();
    send_err_args.insert("kind".into(), JsonValue::String("error".into()));
    send_err_args.insert(
        "title".into(),
        JsonValue::String("Host devbox unreachable".into()),
    );
    send_err_args.insert(
        "body".into(),
        JsonValue::String("SSH connection refused".into()),
    );
    send_err_args.insert("action".into(), JsonValue::String("open_settings".into()));
    let err_toast = extract_tool_payload(&call_tool(
        &mut server,
        106,
        "send_toast",
        JsonValue::Object(send_err_args),
    )?)?;
    assert_eq!(
        err_toast.get("shown").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        err_toast.get("bell_played").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        err_toast.get("active_count").and_then(JsonValue::as_u64),
        Some(1)
    );
    let err_toast_id = err_toast
        .get("toast")
        .and_then(|t| t.get("id"))
        .and_then(JsonValue::as_u64)
        .ok_or("missing toast.id in send_toast response")?;

    let mut send_attn_args = BTreeMap::new();
    send_attn_args.insert("kind".into(), JsonValue::String("attention".into()));
    send_attn_args.insert(
        "title".into(),
        JsonValue::String("alpha needs input".into()),
    );
    send_attn_args.insert("session_id".into(), JsonValue::Integer(1));
    let attn_toast = extract_tool_payload(&call_tool(
        &mut server,
        107,
        "send_toast",
        JsonValue::Object(send_attn_args),
    )?)?;
    assert_eq!(
        attn_toast.get("shown").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        attn_toast.get("bell_played").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        attn_toast.get("active_count").and_then(JsonValue::as_u64),
        Some(2)
    );

    let mut dismiss_one_args = BTreeMap::new();
    dismiss_one_args.insert("toast_id".into(), JsonValue::Integer(err_toast_id as i64));
    let dismissed_one = extract_tool_payload(&call_tool(
        &mut server,
        108,
        "dismiss_toasts",
        JsonValue::Object(dismiss_one_args),
    )?)?;
    assert_eq!(
        dismissed_one.get("dismissed").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        dismissed_one.get("remaining").and_then(JsonValue::as_u64),
        Some(1)
    );

    let dismissed_all = extract_tool_payload(&call_tool(
        &mut server,
        109,
        "dismiss_toasts",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        dismissed_all.get("dismissed").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        dismissed_all.get("remaining").and_then(JsonValue::as_u64),
        Some(0)
    );

    let mut blank_title = BTreeMap::new();
    blank_title.insert("title".into(), JsonValue::String("   ".into()));
    let blank_resp = call_tool(
        &mut server,
        110,
        "send_toast",
        JsonValue::Object(blank_title),
    )?;
    assert_eq!(
        blank_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn mcp_status_bar_settings_get_update_flat_nested_and_validation_parity() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let initial = extract_tool_payload(&call_tool(
        &mut server,
        201,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let sb = initial
        .get("status_bar")
        .and_then(JsonValue::as_object)
        .ok_or("missing status_bar in get_settings")?;
    for key in [
        "visible",
        "show_context_window",
        "show_5h_quota",
        "show_7d_quota",
        "show_pace",
        "show_subagents",
        "show_folder",
        "show_audit_button",
        "show_system_summary",
    ] {
        assert_eq!(sb.get(key).and_then(JsonValue::as_bool), Some(true));
    }

    let mut flat_args = BTreeMap::new();
    flat_args.insert("status_bar_visible".into(), JsonValue::Bool(false));
    flat_args.insert("status_bar_show_pace".into(), JsonValue::Bool(false));
    flat_args.insert("status_bar_show_folder".into(), JsonValue::Bool(false));
    flat_args.insert(
        "status_bar_show_audit_button".into(),
        JsonValue::Bool(false),
    );
    flat_args.insert(
        "status_bar_show_system_summary".into(),
        JsonValue::Bool(false),
    );
    let updated_flat = extract_tool_payload(&call_tool(
        &mut server,
        202,
        "update_settings",
        JsonValue::Object(flat_args),
    )?)?;
    let sb_flat = updated_flat
        .get("status_bar")
        .and_then(JsonValue::as_object)
        .ok_or("missing status_bar after flat update")?;
    assert_eq!(
        sb_flat.get("visible").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_flat.get("show_pace").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_flat.get("show_folder").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_flat
            .get("show_audit_button")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_flat
            .get("show_system_summary")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_flat
            .get("show_context_window")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut nested = BTreeMap::new();
    nested.insert("visible".into(), JsonValue::Bool(true));
    nested.insert("show_context_window".into(), JsonValue::Bool(false));
    nested.insert("show_5h_quota".into(), JsonValue::Bool(false));
    nested.insert("show_7d_quota".into(), JsonValue::Bool(false));
    nested.insert("show_subagents".into(), JsonValue::Bool(false));
    nested.insert("show_folder".into(), JsonValue::Bool(true));
    nested.insert("show_audit_button".into(), JsonValue::Bool(true));
    let mut nested_args = BTreeMap::new();
    nested_args.insert("status_bar".into(), JsonValue::Object(nested));
    let updated_nested = extract_tool_payload(&call_tool(
        &mut server,
        203,
        "update_settings",
        JsonValue::Object(nested_args),
    )?)?;
    let sb_nested = updated_nested
        .get("status_bar")
        .and_then(JsonValue::as_object)
        .ok_or("missing status_bar after nested update")?;
    assert_eq!(
        sb_nested.get("visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        sb_nested
            .get("show_context_window")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_nested.get("show_5h_quota").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_nested.get("show_7d_quota").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_nested.get("show_subagents").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb_nested.get("show_folder").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        sb_nested
            .get("show_audit_button")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut conflict_nested = BTreeMap::new();
    conflict_nested.insert("visible".into(), JsonValue::Bool(true));
    let mut conflict_args = BTreeMap::new();
    conflict_args.insert("status_bar_visible".into(), JsonValue::Bool(false));
    conflict_args.insert("status_bar".into(), JsonValue::Object(conflict_nested));
    let conflict_resp = call_tool(
        &mut server,
        204,
        "update_settings",
        JsonValue::Object(conflict_args),
    )?;
    assert_eq!(
        conflict_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut bad_type = BTreeMap::new();
    bad_type.insert("status_bar".into(), JsonValue::String("on".into()));
    let bad_resp = call_tool(
        &mut server,
        205,
        "update_settings",
        JsonValue::Object(bad_type),
    )?;
    assert_eq!(
        bad_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut unknown_nested = BTreeMap::new();
    unknown_nested.insert("unknown_flag".into(), JsonValue::Bool(true));
    let mut unknown_nested_args = BTreeMap::new();
    unknown_nested_args.insert("status_bar".into(), JsonValue::Object(unknown_nested));
    let unknown_nested_resp = call_tool(
        &mut server,
        206,
        "update_settings",
        JsonValue::Object(unknown_nested_args),
    )?;
    assert_eq!(
        unknown_nested_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut empty_nested_args = BTreeMap::new();
    empty_nested_args.insert("status_bar".into(), JsonValue::Object(BTreeMap::new()));
    let empty_nested_resp = call_tool(
        &mut server,
        207,
        "update_settings",
        JsonValue::Object(empty_nested_args),
    )?;
    assert_eq!(
        empty_nested_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let mut tier_args = BTreeMap::new();
    tier_args.insert("status_bar_visible".into(), JsonValue::Bool(false));
    let tier_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(tier_args))?;
    assert_eq!(tier_cmd.tier(), CapabilityTier::Customize);
    assert_eq!(ControlCommand::GetSettings.tier(), CapabilityTier::Read);

    let mut nested_tier_map = BTreeMap::new();
    nested_tier_map.insert("show_pace".into(), JsonValue::Bool(false));
    let mut nested_tier_args = BTreeMap::new();
    nested_tier_args.insert("status_bar".into(), JsonValue::Object(nested_tier_map));
    let nested_tier_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(nested_tier_args))?;
    assert_eq!(nested_tier_cmd.tier(), CapabilityTier::Customize);

    Ok(())
}

#[test]
fn custom_asset_mcp_tools_are_customize_tier_and_support_full_crud_and_activation() -> TestResult {
    for tool_name in ["list_palettes", "list_ambients", "list_buddy_sprites"] {
        assert_eq!(
            owo_mux_core::tool_tier_by_name(tool_name),
            Some(CapabilityTier::Read),
            "{tool_name} must be classified at CapabilityTier::Read"
        );
    }
    let asset_tools = [
        "create_palette",
        "delete_palette",
        "create_ambient",
        "delete_ambient",
        "create_buddy_sprite",
        "delete_buddy_sprite",
    ];
    for tool_name in asset_tools {
        assert_eq!(
            owo_mux_core::tool_tier_by_name(tool_name),
            Some(CapabilityTier::Customize),
            "{tool_name} must be gated at CapabilityTier::Customize (not Orchestrate)"
        );
    }

    let backend = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(false), backend);

    let list_line = server
        .handle_json_line(r#"{"jsonrpc":"2.0","id":200,"method":"tools/list","params":{}}"#)
        .ok_or("expected tools/list reply")?;
    let list_json = parse_json(&list_line)?;
    let tool_names: Vec<&str> = list_json
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("expected tools array")?
        .iter()
        .filter_map(|item| item.get("name").and_then(JsonValue::as_str))
        .collect();
    for tool_name in asset_tools {
        let canonical = owo_mux_core::canonical_mcp_tool_name(tool_name);
        assert!(
            tool_names.contains(&canonical.as_str()),
            "default customize-tier tools/list must advertise {canonical}"
        );
    }

    let create_palette_args = parse_json(
        r##"{"id":"aurora_neon","label":"Aurora Neon","base_preset":"midnight","colors":{"bg_window":"#0D0820","border_accent":"#FF4FD8"},"activate":true}"##,
    )?;
    let created_palette = extract_tool_payload(&call_tool(
        &mut server,
        201,
        "create_palette",
        create_palette_args,
    )?)?;
    assert_eq!(
        created_palette
            .get("activated")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(server.backend().theme_colors().bg_window, 0x0D0820);

    let palettes_list = extract_tool_payload(&call_tool(
        &mut server,
        202,
        "list_palettes",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        palettes_list
            .get("active_palette")
            .and_then(JsonValue::as_str),
        Some("aurora_neon")
    );
    assert_eq!(
        palettes_list
            .get("active_is_custom")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let set_theme_back = extract_tool_payload(&call_tool(
        &mut server,
        203,
        "set_theme",
        parse_json(r#"{"preset":"aurora_neon"}"#)?,
    )?)?;
    assert_eq!(
        set_theme_back.get("preset").and_then(JsonValue::as_str),
        Some("aurora_neon")
    );

    let deleted_palette = extract_tool_payload(&call_tool(
        &mut server,
        204,
        "delete_palette",
        parse_json(r#"{"id":"aurora_neon"}"#)?,
    )?)?;
    assert_eq!(
        deleted_palette
            .get("reset_to_builtin")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let create_ambient_args = parse_json(
        r##"{"id":"coral_wave","label":"Coral Wave","gradient":[{"pos":0.0,"color":"#101828"},{"pos":1.0,"color":"#F97316"}],"layers":[{"kind":"wave","color":"#38BDF8","opacity":0.4}],"particles":[{"motion":"float","color":"#FFFFFF","count":6}],"events":[{"kind":"streak","color":"#FDE047","period_ms":8000,"duration_ms":2000,"offset_ms":500}],"activate":true}"##,
    )?;
    let created_ambient = extract_tool_payload(&call_tool(
        &mut server,
        205,
        "create_ambient",
        create_ambient_args,
    )?)?;
    assert_eq!(
        created_ambient
            .get("activated")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let ambients_list = extract_tool_payload(&call_tool(
        &mut server,
        206,
        "list_ambients",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        ambients_list
            .get("active_ambient")
            .and_then(JsonValue::as_str),
        Some("coral_wave")
    );

    let settings_updated = extract_tool_payload(&call_tool(
        &mut server,
        207,
        "update_settings",
        parse_json(r#"{"ambient_preset":"coral_wave"}"#)?,
    )?)?;
    assert_eq!(
        settings_updated
            .get("custom_ambient_id")
            .and_then(JsonValue::as_str),
        Some("coral_wave")
    );

    let deleted_ambient = extract_tool_payload(&call_tool(
        &mut server,
        208,
        "delete_ambient",
        parse_json(r#"{"id":"coral_wave"}"#)?,
    )?)?;
    assert_eq!(
        deleted_ambient
            .get("reset_to_builtin")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let create_buddy_args = parse_json(
        r##"{"id":"astro_cat","label":"Astro Cat","description":"Custom test mascot","frames":{"idle":{"format":"pixel_grid","palette":{".":"#00000000","A":"#38BDF8"},"rows":[".AA.","AAAA"]},"working":[{"format":"pixel_grid","palette":{".":"#00000000","A":"#FDE047"},"rows":["AAAA",".AA."]}]},"apply_to_all":true}"##,
    )?;
    let created_buddy = extract_tool_payload(&call_tool(
        &mut server,
        209,
        "create_buddy_sprite",
        create_buddy_args,
    )?)?;
    assert_eq!(
        created_buddy
            .get("applied_to_all")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        server.backend().buddies().active_custom_buddy_id(),
        Some("astro_cat")
    );

    let buddies_list = extract_tool_payload(&call_tool(
        &mut server,
        210,
        "list_buddy_sprites",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        buddies_list
            .get("active_workspace_buddy_id")
            .and_then(JsonValue::as_str),
        Some("astro_cat")
    );

    let set_session_buddy = extract_tool_payload(&call_tool(
        &mut server,
        211,
        "set_buddy_sprite",
        parse_json(r#"{"session_id":1,"custom_buddy_id":"astro_cat"}"#)?,
    )?)?;
    assert_eq!(
        set_session_buddy
            .get("custom_buddy_id")
            .and_then(JsonValue::as_str),
        Some("astro_cat")
    );

    let deleted_buddy = extract_tool_payload(&call_tool(
        &mut server,
        212,
        "delete_buddy_sprite",
        parse_json(r#"{"id":"astro_cat"}"#)?,
    )?)?;
    assert_eq!(
        deleted_buddy
            .get("cleared_references")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(server.backend().buddies().active_custom_buddy_id(), None);

    let bad_traversal = call_tool(
        &mut server,
        213,
        "delete_palette",
        parse_json(r#"{"id":"../etc/passwd"}"#)?,
    )?;
    assert_eq!(
        bad_traversal
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn classify_peer_origin_detects_pty_descendants_external_callers_and_fails_closed() {
    let pty_roots: HashSet<u32> = [200, 300].into_iter().collect();
    let parents: HashMap<u32, u32> = [
        (500, 400),
        (400, 200),
        (200, 100),
        (100, 1),
        (700, 600),
        (600, 1),
        (801, 802),
        (802, 801),
    ]
    .into_iter()
    .collect();
    let lookup = |pid: u32| parents.get(&pid).copied();

    assert_eq!(
        classify_peer_origin(200, &pty_roots, lookup),
        ControlPeerOrigin::InsidePty {
            peer_pid: 200,
            pty_pid: 200,
        }
    );
    assert_eq!(
        classify_peer_origin(500, &pty_roots, lookup),
        ControlPeerOrigin::InsidePty {
            peer_pid: 500,
            pty_pid: 200,
        }
    );
    assert!(classify_peer_origin(500, &pty_roots, lookup).enforces_orchestrate_policy());

    assert_eq!(
        classify_peer_origin(700, &pty_roots, lookup),
        ControlPeerOrigin::External
    );
    assert!(!classify_peer_origin(700, &pty_roots, lookup).enforces_orchestrate_policy());

    assert_eq!(
        classify_peer_origin(0, &pty_roots, lookup),
        ControlPeerOrigin::Unverified
    );
    assert_eq!(
        classify_peer_origin(999, &pty_roots, lookup),
        ControlPeerOrigin::Unverified
    );
    assert_eq!(
        classify_peer_origin(801, &pty_roots, lookup),
        ControlPeerOrigin::Unverified
    );
    assert!(ControlPeerOrigin::Unverified.enforces_orchestrate_policy());

    let deep_start = 10_000_u32;
    let deep_depth = u32::try_from(MAX_PROCESS_ANCESTRY_DEPTH + 4).unwrap_or(100);
    let deep_origin = classify_peer_origin(deep_start, &pty_roots, |pid| {
        if pid >= deep_start && pid < deep_start + deep_depth {
            Some(pid + 1)
        } else {
            Some(1)
        }
    });
    assert_eq!(deep_origin, ControlPeerOrigin::Unverified);

    let pty_tdevs: HashSet<u32> = [0x1000_0005].into_iter().collect();
    assert_eq!(
        classify_peer_origin_with_tty(700, Some(0x1000_0005), &pty_roots, &pty_tdevs, |_| {
            Some(1)
        }),
        ControlPeerOrigin::InsidePty {
            peer_pid: 700,
            pty_pid: 700,
        }
    );
    assert_eq!(
        classify_peer_origin_with_tty(700, Some(u32::MAX), &pty_roots, &pty_tdevs, |_| Some(1)),
        ControlPeerOrigin::External
    );
    assert_eq!(
        classify_peer_origin_with_tty(700, Some(0x1000_0099), &pty_roots, &pty_tdevs, |_| Some(1)),
        ControlPeerOrigin::External
    );
}

#[test]
fn ctl_call_blocks_orchestrate_mutations_from_inside_pty_and_unverified_peers_fail_closed()
-> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;

    let orchestrate_commands = [
        ControlCommand::SendKeys {
            session_id: None,
            text: "echo hi".into(),
            keys: Vec::new(),
            enter: true,
            bracketed_paste: false,
        },
        ControlCommand::ReadTerminal {
            session_id: None,
            scrollback_lines: None,
            offset: None,
            format: owo_mux_core::TerminalOutputFormat::Plain,
            copy_to_clipboard: false,
        },
        ControlCommand::CreateSession {
            host_id: None,
            title: Some("sneaky".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: None,
            activate: false,
        },
        ControlCommand::CloseSession { session_id: None },
        ControlCommand::DispatchTicket {
            ticket_id: TicketId::new("owo-workshop/owo-mux#1"),
            host_id: None,
            agent: None,
        },
        ControlCommand::Quit,
        ControlCommand::UpdateSettings {
            theme_preset: None,
            custom_palette_id: None,
            attention_color: None,
            icon_pack: None,
            custom_buddy_id: None,
            apply_to_all: false,
            show_inline_buddies: None,
            default_sidebar_mode: None,
            terminal_font_size_px: None,
            ambient_visible: None,
            ambient_preset: None,
            custom_ambient_id: None,
            dangerously_skip_permissions: Some(true),
            confirm_close_session: None,
            keep_alive_enabled: None,
            debug_mode: None,
            notifications: NotificationSettingsUpdate::default(),
            status_bar: StatusBarSettingsUpdate::default(),
            terminal: Box::default(),
            reset_terminal_defaults: false,
            speak_tab_mode: None,
            control_tile_hidden: None,
            local_buddy_pack: None,
        },
    ];

    let inside_pty = ControlPeerOrigin::InsidePty {
        peer_pid: 4242,
        pty_pid: 2000,
    };
    for origin in [inside_pty, ControlPeerOrigin::Unverified] {
        for (idx, cmd) in orchestrate_commands.iter().enumerate() {
            let req_id = i64::try_from(idx + 1).unwrap_or(1);
            let line = encode_control_ctl_request(req_id, cmd);
            let mut dispatched = false;
            let resp = handle_control_socket_line_with_health_and_origin(
                &line,
                McpPolicy {
                    allow_orchestrate: false,
                    deny_pty_descendants: true,
                    ..McpPolicy::default()
                },
                origin,
                || JsonValue::Object(BTreeMap::new()),
                |command| {
                    dispatched = true;
                    sim.execute(command)
                },
            );
            assert!(
                !dispatched,
                "orchestrate ctl/call `{}` must be blocked before dispatch for {origin:?}",
                cmd.tool_name()
            );
            let err = decode_control_socket_response(req_id, cmd.tool_name(), cmd.tier(), &resp);
            assert!(
                matches!(err, Err(ControlError::CapabilityDenied { .. })),
                "expected CapabilityDenied for `{}` under {origin:?}, got {err:?}",
                cmd.tool_name()
            );
        }
    }

    let safe_commands = [
        ControlCommand::GetState,
        ControlCommand::FocusNextAttention { activate: false },
        ControlCommand::CycleSession {
            direction: CycleDirection::Next,
            activate: false,
        },
        ControlCommand::SetTheme {
            preset: Some(ThemePreset::Nord),
            custom_palette_id: None,
            overrides: ThemeOverrides::default(),
        },
        ControlCommand::UpdateSettings {
            theme_preset: Some(ThemePreset::OwoBrass),
            custom_palette_id: None,
            attention_color: None,
            icon_pack: None,
            custom_buddy_id: None,
            apply_to_all: false,
            show_inline_buddies: None,
            default_sidebar_mode: None,
            terminal_font_size_px: None,
            ambient_visible: None,
            ambient_preset: None,
            custom_ambient_id: None,
            dangerously_skip_permissions: None,
            confirm_close_session: None,
            keep_alive_enabled: None,
            debug_mode: None,
            notifications: NotificationSettingsUpdate::default(),
            status_bar: StatusBarSettingsUpdate::default(),
            terminal: Box::default(),
            reset_terminal_defaults: false,
            speak_tab_mode: None,
            control_tile_hidden: None,
            local_buddy_pack: None,
        },
    ];
    for (idx, cmd) in safe_commands.iter().enumerate() {
        let req_id = i64::try_from(idx + 100).unwrap_or(100);
        let line = encode_control_ctl_request(req_id, cmd);
        let resp = handle_control_socket_line_with_health_and_origin(
            &line,
            McpPolicy::default(),
            inside_pty,
            || JsonValue::Object(BTreeMap::new()),
            |command| sim.execute(command),
        );
        let decoded = decode_control_socket_response(req_id, cmd.tool_name(), cmd.tier(), &resp);
        assert!(
            decoded.is_ok(),
            "expected safe ctl/call `{}` to succeed from InsidePty, got {decoded:?}",
            cmd.tool_name()
        );
    }

    let create_cmd = ControlCommand::CreateSession {
        host_id: None,
        title: Some("opted-in".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: None,
        folder_id: None,
        activate: false,
    };
    let allow_line = encode_control_ctl_request(200, &create_cmd);
    let allow_resp = handle_control_socket_line_with_health_and_origin(
        &allow_line,
        McpPolicy::with_orchestrate(true),
        inside_pty,
        || JsonValue::Object(BTreeMap::new()),
        |command| sim.execute(command),
    );
    assert!(
        decode_control_socket_response(
            200,
            "create_session",
            CapabilityTier::Orchestrate,
            &allow_resp
        )
        .is_ok()
    );

    let ext_line = encode_control_ctl_request(201, &create_cmd);
    let ext_resp = handle_control_socket_line_with_health_and_origin(
        &ext_line,
        McpPolicy::default(),
        ControlPeerOrigin::External,
        || JsonValue::Object(BTreeMap::new()),
        |command| sim.execute(command),
    );
    assert!(
        decode_control_socket_response(
            201,
            "create_session",
            CapabilityTier::Orchestrate,
            &ext_resp
        )
        .is_ok()
    );

    Ok(())
}

#[test]
fn mcp_terminal_settings_get_update_reset_and_mirroring() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let initial_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_settings","arguments":{}}}"#,
    )?;
    let initial = extract_tool_payload(&initial_resp)?;
    assert_eq!(
        initial
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(13)
    );
    let initial_term = initial
        .get("terminal")
        .and_then(JsonValue::as_object)
        .ok_or("missing terminal object in get_settings")?;
    assert_eq!(
        initial_term.get("font_family").and_then(JsonValue::as_str),
        Some("0xProto")
    );
    assert_eq!(
        initial_term.get("font_size_px").and_then(JsonValue::as_i64),
        Some(13)
    );
    assert_eq!(
        initial_term
            .get("ansi_palette_preset")
            .and_then(JsonValue::as_str),
        Some("theme_default")
    );

    let update_resp = call_mcp(
        &mut server,
        r##"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"update_settings","arguments":{"terminal":{"font_family":"JetBrains Mono","font_size_px":16,"line_height_percent":160,"font_ligatures":true,"font_features":["+liga","-calt","ss01=2"],"ansi_palette_preset":"catppuccin_mocha","ansi_palette_overrides":{"1":"#FF1122","14":"#33CCFF"},"background_color":"#11121D","foreground_color":"#E6E9FF","selection_background":"#334466","selection_foreground":"#FFFFFF","bold_is_bright":true,"minimum_contrast_tenths":45,"cursor_style":"bar","cursor_blink":true,"cursor_opacity_percent":85,"cursor_color":"#F5E0DC","cursor_text_color":"#11121D","padding_x_px":14,"padding_y_px":12,"scrollback_limit_bytes":20971520,"mouse_scroll_multiplier":5,"copy_on_select":true,"macos_option_as_alt":false,"mouse_hide_while_typing":true,"clipboard_write_policy":"deny","predictive_echo":true}}}}"##,
    )?;
    let updated = extract_tool_payload(&update_resp)?;
    assert_eq!(
        updated
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(16)
    );
    let term = updated
        .get("terminal")
        .and_then(JsonValue::as_object)
        .ok_or("missing terminal object in update_settings")?;
    assert_eq!(
        term.get("font_family").and_then(JsonValue::as_str),
        Some("JetBrains Mono")
    );
    assert_eq!(
        term.get("font_size_px").and_then(JsonValue::as_i64),
        Some(16)
    );
    assert_eq!(
        term.get("line_height_percent").and_then(JsonValue::as_i64),
        Some(160)
    );
    assert_eq!(
        term.get("font_ligatures").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("ansi_palette_preset").and_then(JsonValue::as_str),
        Some("catppuccin_mocha")
    );
    let overrides = term
        .get("ansi_palette_overrides")
        .and_then(JsonValue::as_object)
        .ok_or("missing ansi_palette_overrides")?;
    assert_eq!(
        overrides.get("1").and_then(JsonValue::as_str),
        Some("#FF1122")
    );
    assert_eq!(
        overrides.get("14").and_then(JsonValue::as_str),
        Some("#33CCFF")
    );
    assert_eq!(
        term.get("background_color").and_then(JsonValue::as_str),
        Some("#11121D")
    );
    assert_eq!(
        term.get("foreground_color").and_then(JsonValue::as_str),
        Some("#E6E9FF")
    );
    assert_eq!(
        term.get("selection_background").and_then(JsonValue::as_str),
        Some("#334466")
    );
    assert_eq!(
        term.get("selection_foreground").and_then(JsonValue::as_str),
        Some("#FFFFFF")
    );
    assert_eq!(
        term.get("bold_is_bright").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("minimum_contrast_tenths")
            .and_then(JsonValue::as_i64),
        Some(45)
    );
    assert_eq!(
        term.get("cursor_style").and_then(JsonValue::as_str),
        Some("bar")
    );
    assert_eq!(
        term.get("cursor_blink").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("cursor_opacity_percent")
            .and_then(JsonValue::as_i64),
        Some(85)
    );
    assert_eq!(
        term.get("cursor_color").and_then(JsonValue::as_str),
        Some("#F5E0DC")
    );
    assert_eq!(
        term.get("cursor_text_color").and_then(JsonValue::as_str),
        Some("#11121D")
    );
    assert_eq!(
        term.get("padding_x_px").and_then(JsonValue::as_i64),
        Some(14)
    );
    assert_eq!(
        term.get("padding_y_px").and_then(JsonValue::as_i64),
        Some(12)
    );
    assert_eq!(
        term.get("scrollback_limit_bytes")
            .and_then(JsonValue::as_i64),
        Some(20_971_520)
    );
    assert_eq!(
        term.get("mouse_scroll_multiplier")
            .and_then(JsonValue::as_i64),
        Some(5)
    );
    assert_eq!(
        term.get("copy_on_select").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("macos_option_as_alt").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        term.get("mouse_hide_while_typing")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("predictive_echo").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        term.get("clipboard_write_policy")
            .and_then(JsonValue::as_str),
        Some("deny")
    );

    let flat_font_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"update_settings","arguments":{"terminal_font_size_px":18}}}"#,
    )?;
    let flat_updated = extract_tool_payload(&flat_font_resp)?;
    assert_eq!(
        flat_updated
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(18)
    );
    assert_eq!(
        flat_updated
            .get("terminal")
            .and_then(|t| t.get("font_size_px"))
            .and_then(JsonValue::as_i64),
        Some(18)
    );

    let reset_with_sibling_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"update_settings","arguments":{"reset_terminal_defaults":true,"terminal":{"font_family":"Fira Code","font_size_px":15}}}}"#,
    )?;
    let reset_sibling = extract_tool_payload(&reset_with_sibling_resp)?;
    assert_eq!(
        reset_sibling
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(15)
    );
    let reset_term = reset_sibling
        .get("terminal")
        .and_then(JsonValue::as_object)
        .ok_or("missing terminal object after reset")?;
    assert_eq!(
        reset_term.get("font_family").and_then(JsonValue::as_str),
        Some("Fira Code")
    );
    assert_eq!(
        reset_term
            .get("ansi_palette_preset")
            .and_then(JsonValue::as_str),
        Some("theme_default")
    );
    assert_eq!(
        reset_term.get("cursor_style").and_then(JsonValue::as_str),
        Some("block")
    );
    assert_eq!(
        reset_term.get("padding_x_px").and_then(JsonValue::as_i64),
        Some(10)
    );

    let reset_only_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"update_settings","arguments":{"reset_terminal_defaults":true}}}"#,
    )?;
    let reset_only = extract_tool_payload(&reset_only_resp)?;
    assert_eq!(
        reset_only
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(13)
    );
    assert_eq!(
        reset_only
            .get("terminal")
            .and_then(|t| t.get("font_family"))
            .and_then(JsonValue::as_str),
        Some("0xProto")
    );

    let wire_args = parse_json(
        r##"{"reset_terminal_defaults":true,"terminal":{"font_family":"Iosevka","ansi_palette_overrides":{"2":"#00FF00","3":null},"cursor_blink":null}}"##,
    )?;
    let parsed_cmd = ControlCommand::from_tool_call("update_settings", &wire_args)?;
    let round_tripped =
        ControlCommand::from_tool_call("update_settings", &parsed_cmd.to_wire_params())?;
    assert_eq!(parsed_cmd, round_tripped);

    Ok(())
}

#[test]
fn mcp_terminal_settings_fail_closed_validation_and_conflict_rejection() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let invalid_cases = [
        r#"{"terminal_font_size_px":16,"terminal":{"font_size_px":14}}"#,
        r#"{"terminal_font_size_px":16,"terminal":{"font_size_px":16}}"#,
        r#"{"terminal_font_size_px":16,"terminal":{"font_size_px":null}}"#,
        r#"{"terminal":{"unknown_key":true}}"#,
        r#"{"terminal":{"font_features":[{"tag":"liga","value":1,"bogus":true}]}}"#,
        r#"{"terminal":{"font_size_px":8}}"#,
        r#"{"terminal":{"font_size_px":29}}"#,
        r#"{"terminal":{"line_height_percent":99}}"#,
        r#"{"terminal":{"line_height_percent":201}}"#,
        r#"{"terminal":{"minimum_contrast_tenths":9}}"#,
        r#"{"terminal":{"minimum_contrast_tenths":211}}"#,
        r#"{"terminal":{"cursor_opacity_percent":9}}"#,
        r#"{"terminal":{"cursor_opacity_percent":101}}"#,
        r#"{"terminal":{"padding_x_px":-1}}"#,
        r#"{"terminal":{"padding_x_px":49}}"#,
        r#"{"terminal":{"padding_y_px":49}}"#,
        r#"{"terminal":{"scrollback_limit_bytes":-1}}"#,
        r#"{"terminal":{"scrollback_limit_bytes":104857601}}"#,
        r#"{"terminal":{"mouse_scroll_multiplier":0}}"#,
        r#"{"terminal":{"mouse_scroll_multiplier":11}}"#,
        r#"{"terminal":{"background_color":"not-a-color"}}"#,
        r#"{"terminal":{"ansi_palette_preset":"nonexistent_palette"}}"#,
        r#"{"terminal":{"cursor_style":"diamond"}}"#,
        r#"{"terminal":{"clipboard_write_policy":"prompt"}}"#,
        r#"{"terminal":{"font_family":""}}"#,
        r#"{"terminal":{}}"#,
        r#"{"terminal":"not-an-object"}"#,
    ];

    for (idx, payload) in invalid_cases.iter().enumerate() {
        let req_id = idx + 10;
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{req_id},"method":"tools/call","params":{{"name":"update_settings","arguments":{payload}}}}}"#
        );
        let resp = call_mcp(&mut server, &line)?;
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_INVALID_PARAMS),
            "expected INVALID_PARAMS for payload: {payload}, got {resp:?}"
        );
    }

    let after_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"get_settings","arguments":{}}}"#,
    )?;
    let after = extract_tool_payload(&after_resp)?;
    assert_eq!(
        after
            .get("terminal")
            .and_then(|t| t.get("font_family"))
            .and_then(JsonValue::as_str),
        Some("0xProto")
    );
    assert_eq!(
        after
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_i64),
        Some(13)
    );

    Ok(())
}

#[test]
fn mcp_list_terminal_themes_returns_all_eleven_schemes_and_active_preset() -> TestResult {
    assert_eq!(
        tool_tier_by_name("list_terminal_themes"),
        Some(CapabilityTier::Read)
    );
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_terminal_themes","arguments":{}}}"#,
    )?;
    let payload = extract_tool_payload(&resp)?;
    assert_eq!(
        payload.get("active_preset").and_then(JsonValue::as_str),
        Some("theme_default")
    );
    let presets = payload
        .get("presets")
        .and_then(JsonValue::as_array)
        .ok_or("missing presets array")?;
    assert_eq!(presets.len(), TerminalPalettePreset::ALL.len());
    assert_eq!(presets.len(), 11);

    let first = presets
        .first()
        .and_then(JsonValue::as_object)
        .ok_or("missing first preset")?;
    assert_eq!(
        first.get("id").and_then(JsonValue::as_str),
        Some("theme_default")
    );
    assert_eq!(
        first.get("label").and_then(JsonValue::as_str),
        Some("Theme Default")
    );
    assert_eq!(
        first.get("is_light").and_then(JsonValue::as_bool),
        Some(false)
    );
    for color_key in ["background", "foreground", "cursor", "selection_background"] {
        let hex = first
            .get(color_key)
            .and_then(JsonValue::as_str)
            .ok_or("missing color key")?;
        assert!(hex.starts_with('#') && hex.len() == 7, "bad hex {hex}");
    }
    let palette_16 = first
        .get("palette_16")
        .and_then(JsonValue::as_array)
        .ok_or("missing palette_16")?;
    assert_eq!(palette_16.len(), 16);

    let _ = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"update_settings","arguments":{"terminal":{"ansi_palette_preset":"tokyo_night"}}}}"#,
    )?;
    let resp_after = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_terminal_themes","arguments":{}}}"#,
    )?;
    let payload_after = extract_tool_payload(&resp_after)?;
    assert_eq!(
        payload_after
            .get("active_preset")
            .and_then(JsonValue::as_str),
        Some("tokyo_night")
    );

    let bad = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_terminal_themes","arguments":{"extra":1}}}"#,
    )?;
    assert_eq!(
        bad.get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn mcp_import_ghostty_config_content_path_dry_run_and_symlink_rejection() -> TestResult {
    assert_eq!(
        tool_tier_by_name("import_ghostty_config"),
        Some(CapabilityTier::Customize)
    );
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let dry_run_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"import_ghostty_config","arguments":{"content":"font-family = JetBrains Mono\nfont-size = 16\ntheme = Tokyo Night\ncursor-style = bar\nunknown-ghostty-key = 42\n","dry_run":true}}}"#,
    )?;
    let dry_run = extract_tool_payload(&dry_run_resp)?;
    assert_eq!(
        dry_run.get("applied").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        dry_run.get("source").and_then(JsonValue::as_str),
        Some("inline")
    );
    let applied_keys = dry_run
        .get("applied_keys")
        .and_then(JsonValue::as_array)
        .ok_or("missing applied_keys")?;
    assert!(
        applied_keys
            .iter()
            .any(|v| v.as_str() == Some("font-family"))
    );
    assert!(applied_keys.iter().any(|v| v.as_str() == Some("theme")));
    let ignored_keys = dry_run
        .get("ignored_keys")
        .and_then(JsonValue::as_array)
        .ok_or("missing ignored_keys")?;
    assert!(
        ignored_keys
            .iter()
            .any(|v| v.as_str() == Some("unknown-ghostty-key"))
    );
    assert_eq!(
        dry_run
            .get("settings")
            .and_then(|s| s.get("terminal"))
            .and_then(|t| t.get("font_family"))
            .and_then(JsonValue::as_str),
        Some("JetBrains Mono")
    );
    assert_eq!(
        dry_run
            .get("settings")
            .and_then(|s| s.get("terminal_font_size_px"))
            .and_then(JsonValue::as_i64),
        Some(16)
    );

    let live_after_dry = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_settings","arguments":{}}}"#,
    )?)?;
    assert_eq!(
        live_after_dry
            .get("terminal")
            .and_then(|t| t.get("font_family"))
            .and_then(JsonValue::as_str),
        Some("0xProto")
    );

    let applied_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"import_ghostty_config","arguments":{"content":"font-family = JetBrains Mono\nfont-size = 17\ntheme = Dracula\n"}}}"#,
    )?;
    let applied = extract_tool_payload(&applied_resp)?;
    assert_eq!(
        applied.get("applied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        applied
            .get("settings")
            .and_then(|s| s.get("terminal_font_size_px"))
            .and_then(JsonValue::as_i64),
        Some(17)
    );
    assert_eq!(
        applied
            .get("settings")
            .and_then(|s| s.get("terminal"))
            .and_then(|t| t.get("ansi_palette_preset"))
            .and_then(JsonValue::as_str),
        Some("dracula")
    );

    let fixture = TempFixtureDir::new("ghostty-import")?;
    let cfg_path = fixture.path().join("config");
    fs::write(
        &cfg_path,
        "font-family = Menlo\nfont-size = 14\ntheme = Nord\ncopy-on-select = true\n",
    )?;
    let path_json = JsonValue::String(cfg_path.display().to_string()).to_json_string();
    let file_resp = call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"import_ghostty_config","arguments":{{"path":{path_json}}}}}}}"#
        ),
    )?;
    let file_imported = extract_tool_payload(&file_resp)?;
    assert_eq!(
        file_imported.get("applied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        file_imported.get("source").and_then(JsonValue::as_str),
        Some(cfg_path.display().to_string().as_str())
    );
    assert_eq!(
        file_imported
            .get("settings")
            .and_then(|s| s.get("terminal"))
            .and_then(|t| t.get("ansi_palette_preset"))
            .and_then(JsonValue::as_str),
        Some("nord")
    );

    #[cfg(unix)]
    {
        let link_path = fixture.path().join("config-link");
        std::os::unix::fs::symlink(&cfg_path, &link_path)?;
        let link_json = JsonValue::String(link_path.display().to_string()).to_json_string();
        let symlink_resp = call_mcp(
            &mut server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"import_ghostty_config","arguments":{{"path":{link_json},"dry_run":true}}}}}}"#
            ),
        )?;
        assert_ne!(
            symlink_resp
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(true),
            "symlinked Ghostty regular file must be accepted read-only: {symlink_resp:?}"
        );

        let dir_link_path = fixture.path().join("dir-link");
        std::os::unix::fs::symlink(fixture.path(), &dir_link_path)?;
        let dir_link_json =
            JsonValue::String(dir_link_path.display().to_string()).to_json_string();
        let dir_link_resp = call_mcp(
            &mut server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":51,"method":"tools/call","params":{{"name":"import_ghostty_config","arguments":{{"path":{dir_link_json}}}}}}}"#
            ),
        )?;
        assert_eq!(
            dir_link_resp
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(true),
            "symlink to non-regular file must fail closed"
        );
    }

    let both_err = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"import_ghostty_config","arguments":{"path":"/tmp/x","content":"font-size = 14"}}}"#,
    )?;
    assert_eq!(
        both_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let oversized = "a".repeat(MAX_GHOSTTY_CONFIG_BYTES + 1);
    let mut oversized_args = BTreeMap::new();
    oversized_args.insert("content".into(), JsonValue::String(oversized));
    let oversized_res =
        ControlCommand::from_tool_call("import_ghostty_config", &JsonValue::Object(oversized_args));
    assert!(matches!(
        oversized_res,
        Err(ControlError::InvalidParams { .. })
    ));

    Ok(())
}

#[test]
fn mcp_navigate_ui_settings_tab_and_validation() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let opened = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"navigate_ui","arguments":{"target":"settings","action":"open","tab":"terminal"}}}"#,
    )?)?;
    assert_eq!(
        opened
            .get("ui")
            .and_then(|u| u.get("settings_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        opened
            .get("ui")
            .and_then(|u| u.get("settings_tab"))
            .and_then(JsonValue::as_str),
        Some("terminal")
    );

    let switched = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"navigate_ui","arguments":{"target":"settings","action":"open","tab":"hosts"}}}"#,
    )?)?;
    assert_eq!(
        switched
            .get("ui")
            .and_then(|u| u.get("settings_tab"))
            .and_then(JsonValue::as_str),
        Some("hosts")
    );

    let closed = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"navigate_ui","arguments":{"target":"settings","action":"close"}}}"#,
    )?)?;
    assert_eq!(
        closed
            .get("ui")
            .and_then(|u| u.get("settings_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        closed.get("ui").and_then(|u| u.get("settings_tab")),
        Some(&JsonValue::Null)
    );

    for bad_args in [
        r#"{"target":"settings","action":"close","tab":"terminal"}"#,
        r#"{"target":"settings","action":"open","tab":"invalid_tab"}"#,
        r#"{"target":"kanban","action":"open","tab":"terminal"}"#,
    ] {
        let resp = call_mcp(
            &mut server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"navigate_ui","arguments":{bad_args}}}}}"#
            ),
        )?;
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_INVALID_PARAMS),
            "expected INVALID_PARAMS for {bad_args}"
        );
    }

    let cmd = ControlCommand::NavigateUi {
        target: UiNavigationTarget::Settings {
            open: true,
            tab: Some(SettingsTab::Terminal),
        },
    };
    let round_tripped = ControlCommand::from_tool_call("navigate_ui", &cmd.to_wire_params())?;
    assert_eq!(cmd, round_tripped);

    Ok(())
}

#[test]
fn settings_open_lands_on_one_mux_webview_session_not_a_window() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);
    let call = |server: &mut McpServer<SimControlServer>, name: &str, args: &str| {
        call_mcp(
            server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
            ),
        )
        .and_then(|resp| extract_tool_payload(&resp))
    };
    let center = |state: &JsonValue, key: &str| {
        state
            .get("center_view")
            .and_then(|c| c.get(key))
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
    };
    let mux_sessions = |state: &JsonValue| {
        state
            .get("sessions")
            .and_then(JsonValue::as_array)
            .map(|sessions| {
                sessions
                    .iter()
                    .filter(|s| {
                        s.get("webview")
                            .and_then(|w| w.get("surface"))
                            .and_then(JsonValue::as_str)
                            == Some("mux")
                    })
                    .count()
            })
    };
    let settings_tab = |state: &JsonValue| {
        state
            .get("ui")
            .and_then(|u| u.get("settings_tab"))
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
    };

    call(
        &mut server,
        "navigate_ui",
        r#"{"target":"settings","action":"open","tab":"terminal"}"#,
    )?;
    let state = call(&mut server, "get_state", "{}")?;
    assert_eq!(center(&state, "kind").as_deref(), Some("webview_session"));
    assert_eq!(center(&state, "surface").as_deref(), Some("mux"));
    assert_eq!(center(&state, "path").as_deref(), Some("terminal"));
    assert_eq!(mux_sessions(&state), Some(1));
    assert_eq!(settings_tab(&state).as_deref(), Some("terminal"));

    call(
        &mut server,
        "navigate_ui",
        r#"{"target":"settings","action":"open","tab":"hosts"}"#,
    )?;
    call(
        &mut server,
        "navigate_ui",
        r#"{"target":"settings","action":"open"}"#,
    )?;
    let state = call(&mut server, "get_state", "{}")?;
    assert_eq!(center(&state, "path").as_deref(), Some("hosts"));
    assert_eq!(mux_sessions(&state), Some(1));
    assert_eq!(settings_tab(&state).as_deref(), Some("hosts"));

    call(
        &mut server,
        "navigate_ui",
        r#"{"target":"settings","action":"close"}"#,
    )?;
    let state = call(&mut server, "get_state", "{}")?;
    assert_eq!(center(&state, "kind").as_deref(), Some("terminal"));
    assert_eq!(mux_sessions(&state), Some(0));
    Ok(())
}

#[test]
fn open_ui_surface_opens_webview_sessions_refocuses_existing_and_rejects_bad_input() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let center_kind = |payload: &JsonValue| {
        payload
            .get("center_view")
            .and_then(|c| c.get("kind"))
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
    };
    let get_state = |server: &mut McpServer<SimControlServer>, id: u32| {
        call_mcp(
            server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"get_state","arguments":{{}}}}}}"#
            ),
        )
        .and_then(|resp| extract_tool_payload(&resp))
    };
    let open = |server: &mut McpServer<SimControlServer>, args: &str| {
        call_mcp(
            server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"open_ui_surface","arguments":{args}}}}}"#
            ),
        )
    };

    assert_eq!(
        center_kind(&get_state(&mut server, 1)?).as_deref(),
        Some("terminal")
    );

    let mux = extract_tool_payload(&open(&mut server, r#"{"surface":"mux"}"#)?)?;
    assert_eq!(mux.get("opened").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(mux.get("created").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        mux.get("uri").and_then(JsonValue::as_str),
        Some("owo-ui://mux/")
    );
    assert_eq!(center_kind(&mux).as_deref(), Some("webview_session"));
    let mux_id = mux.get("session_id").and_then(JsonValue::as_i64);
    assert!(mux_id.is_some());

    let jobs = extract_tool_payload(&open(&mut server, r#"{"surface":"print","path":"jobs"}"#)?)?;
    assert_eq!(jobs.get("created").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(jobs.get("path").and_then(JsonValue::as_str), Some("jobs"));
    assert_eq!(
        jobs.get("uri").and_then(JsonValue::as_str),
        Some("owo-ui://print/#/jobs")
    );
    assert_ne!(jobs.get("session_id").and_then(JsonValue::as_i64), mux_id);

    let state = get_state(&mut server, 2)?;
    let sessions = state
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or("get_state.sessions missing")?;
    assert_eq!(sessions.len(), 3);
    let webview_count = sessions
        .iter()
        .filter(|s| {
            s.get("webview")
                .is_some_and(|w| !matches!(w, JsonValue::Null))
        })
        .count();
    assert_eq!(webview_count, 2);
    assert_eq!(
        state
            .get("center_view")
            .and_then(|c| c.get("surface"))
            .and_then(JsonValue::as_str),
        Some("print")
    );

    let again = extract_tool_payload(&open(&mut server, r#"{"surface":"mux"}"#)?)?;
    assert_eq!(
        again.get("created").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(again.get("session_id").and_then(JsonValue::as_i64), mux_id);
    assert_eq!(
        again
            .get("center_view")
            .and_then(|c| c.get("surface"))
            .and_then(JsonValue::as_str),
        Some("mux")
    );

    for bad_args in [
        r#"{"surface":"https://evil.example"}"#,
        r#"{"surface":"unknown"}"#,
        r#"{}"#,
        r#"{"surface":"mux","extra":true}"#,
        r#"{"surface":"print","path":"../etc"}"#,
        r#"{"surface":"print","path":"javascript:alert(1)"}"#,
        r#"{"surface":"print","path":"/jobs"}"#,
        r#"{"surface":"print","path":7}"#,
    ] {
        let resp = open(&mut server, bad_args)?;
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_INVALID_PARAMS),
            "expected INVALID_PARAMS for {bad_args}"
        );
    }

    let closed = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"close_center_view","arguments":{}}}"#,
    )?)?;
    assert_eq!(
        closed.get("had_active_view").and_then(JsonValue::as_bool),
        Some(true)
    );
    let after_close = get_state(&mut server, 6)?;
    assert_eq!(
        after_close
            .get("sessions")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(2)
    );

    for surface in owo_mux_core::OwOUiSurface::ALL {
        for path in [None, Some("setup/keys")] {
            let cmd = ControlCommand::OpenUiSurface {
                target: owo_mux_core::OwOUiWebViewTarget::new(surface, path)?,
            };
            let rt = ControlCommand::from_tool_call("open_ui_surface", &cmd.to_wire_params())?;
            assert_eq!(cmd, rt);
        }
    }

    let macros = extract_tool_payload(&open(
        &mut server,
        r#"{"surface":"macros","path":"setup"}"#,
    )?)?;
    assert_eq!(
        macros.get("uri").and_then(JsonValue::as_str),
        Some("owo-ui://macros/#/setup")
    );
    assert_eq!(
        macros
            .get("center_view")
            .and_then(|c| c.get("title"))
            .and_then(JsonValue::as_str),
        Some("OwO Macros · setup")
    );

    let maker = extract_tool_payload(&open(&mut server, r#"{"surface":"maker","path":"dfm"}"#)?)?;
    assert_eq!(
        maker.get("uri").and_then(JsonValue::as_str),
        Some("owo-ui://maker/#/dfm")
    );
    assert_eq!(
        maker
            .get("center_view")
            .and_then(|c| c.get("title"))
            .and_then(JsonValue::as_str),
        Some("OwO Maker · dfm")
    );

    let tools_list = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/list","params":{}}"#,
    )?;
    let open_ui_schema = tools_list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .and_then(|tools| {
            tools.iter().find(|t| {
                t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_open_ui_surface")
            })
        })
        .and_then(|t| t.get("inputSchema"))
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("surface"))
        .and_then(|s| s.get("enum"))
        .and_then(JsonValue::as_array)
        .ok_or("open_ui_surface schema enum missing")?;
    let enum_values: Vec<&str> = open_ui_schema
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(
        enum_values,
        vec![
            "config", "mux", "speak", "hardware", "macros", "maker", "harness", "install",
            "approve", "print",
        ]
    );
    let close_rt = ControlCommand::from_tool_call(
        "close_center_view",
        &ControlCommand::CloseCenterView.to_wire_params(),
    )?;
    assert_eq!(close_rt, ControlCommand::CloseCenterView);

    Ok(())
}

#[test]
fn mcp_debug_mode_defaults_off_toggles_in_customize_tier_and_exposes_in_get_state() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let initial_settings = extract_tool_payload(&call_tool(
        &mut server,
        1,
        "get_settings",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        initial_settings
            .get("debug_mode")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let initial_state = extract_tool_payload(&call_tool(
        &mut server,
        2,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        initial_state
            .get("settings")
            .and_then(|s| s.get("debug_mode"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut enable_args = BTreeMap::new();
    enable_args.insert("debug_mode".into(), JsonValue::Bool(true));
    let enable_cmd =
        ControlCommand::from_tool_call("update_settings", &JsonValue::Object(enable_args.clone()))?;
    assert_eq!(enable_cmd.tier(), CapabilityTier::Customize);
    let round_tripped =
        ControlCommand::from_tool_call("update_settings", &enable_cmd.to_wire_params())?;
    assert_eq!(enable_cmd, round_tripped);

    let enabled = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "update_settings",
        JsonValue::Object(enable_args),
    )?)?;
    assert_eq!(
        enabled.get("debug_mode").and_then(JsonValue::as_bool),
        Some(true)
    );

    let state_after_enable = extract_tool_payload(&call_tool(
        &mut server,
        4,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        state_after_enable
            .get("settings")
            .and_then(|s| s.get("debug_mode"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut disable_args = BTreeMap::new();
    disable_args.insert("debug_mode".into(), JsonValue::Bool(false));
    let disabled = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "update_settings",
        JsonValue::Object(disable_args),
    )?)?;
    assert_eq!(
        disabled.get("debug_mode").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut bad_args = BTreeMap::new();
    bad_args.insert("debug_mode".into(), JsonValue::String("true".into()));
    let bad_resp = call_tool(
        &mut server,
        6,
        "update_settings",
        JsonValue::Object(bad_args),
    )?;
    assert_eq!(
        bad_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    let tools_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#,
    )?;
    let tools = tools_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools array in tools/list")?;
    let update_tool = tools
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_update_settings"))
        .ok_or("missing update_settings tool descriptor")?;
    let debug_prop = update_tool
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("debug_mode"))
        .ok_or("missing debug_mode property in update_settings schema")?;
    assert_eq!(
        debug_prop.get("type").and_then(JsonValue::as_str),
        Some("boolean")
    );

    Ok(())
}

#[test]
fn mcp_debug_hud_and_benchmark_gate_fail_closed_and_track_state() -> TestResult {
    let mut server = McpServer::new(
        McpPolicy::with_orchestrate(false),
        SimControlServer::new_with_local_session()?,
    );

    let denied_hud = call_tool(
        &mut server,
        101,
        "toggle_debug_hud",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        denied_hud
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let denied_hud_text = denied_hud
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .ok_or("missing error text for gated toggle_debug_hud")?;
    assert!(
        denied_hud_text.contains("enable Debug Mode first"),
        "unexpected gated HUD error: {denied_hud_text}"
    );

    let denied_bench = call_tool(
        &mut server,
        102,
        "run_debug_benchmark",
        JsonValue::Object(BTreeMap::new()),
    )?;
    assert_eq!(
        denied_bench
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut nav_denied_args = BTreeMap::new();
    nav_denied_args.insert("target".into(), JsonValue::String("debug_hud".into()));
    nav_denied_args.insert("action".into(), JsonValue::String("open".into()));
    let denied_nav = call_tool(
        &mut server,
        103,
        "navigate_ui",
        JsonValue::Object(nav_denied_args),
    )?;
    assert_eq!(
        denied_nav
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut enable_args = BTreeMap::new();
    enable_args.insert("debug_mode".into(), JsonValue::Bool(true));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        104,
        "update_settings",
        JsonValue::Object(enable_args),
    )?)?;

    let toggled_on = extract_tool_payload(&call_tool(
        &mut server,
        105,
        "toggle_debug_hud",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        toggled_on
            .get("debug_hud_open")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let state_open = extract_tool_payload(&call_tool(
        &mut server,
        106,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        state_open
            .get("debug_hud_open")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        state_open
            .get("ui")
            .and_then(|u| u.get("debug_hud_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let bench_report = extract_tool_payload(&call_tool(
        &mut server,
        107,
        "run_debug_benchmark",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    let bench_results = bench_report
        .get("results")
        .and_then(JsonValue::as_array)
        .ok_or("missing benchmark results array")?;
    assert_eq!(bench_results.len(), 4);

    let mut close_args = BTreeMap::new();
    close_args.insert("open".into(), JsonValue::Bool(false));
    let closed_hud = extract_tool_payload(&call_tool(
        &mut server,
        108,
        "toggle_debug_hud",
        JsonValue::Object(close_args),
    )?)?;
    assert_eq!(
        closed_hud
            .get("debug_hud_open")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut nav_open_args = BTreeMap::new();
    nav_open_args.insert("target".into(), JsonValue::String("debug_hud".into()));
    nav_open_args.insert("action".into(), JsonValue::String("open".into()));
    let nav_opened = extract_tool_payload(&call_tool(
        &mut server,
        109,
        "navigate_ui",
        JsonValue::Object(nav_open_args),
    )?)?;
    assert_eq!(
        nav_opened
            .get("ui")
            .and_then(|u| u.get("debug_hud_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut disable_args = BTreeMap::new();
    disable_args.insert("debug_mode".into(), JsonValue::Bool(false));
    let _ = extract_tool_payload(&call_tool(
        &mut server,
        110,
        "update_settings",
        JsonValue::Object(disable_args),
    )?)?;
    let state_after_disable = extract_tool_payload(&call_tool(
        &mut server,
        111,
        "get_state",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        state_after_disable
            .get("debug_hud_open")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let tools_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":112,"method":"tools/list"}"#,
    )?;
    let tools = tools_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools array")?;
    assert!(
        tools
            .iter()
            .any(|t| t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_toggle_debug_hud"))
    );
    assert!(tools.iter().any(|t| {
        t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_run_debug_benchmark")
    }));

    Ok(())
}

#[test]
fn external_app_session_mcp_round_trip_status_transitions_and_stage_rect_contract() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let registered = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Render Monitor","bundle_id":"com.example.render","app_name":"Render Monitor","pid":5150,"folder":"Companions"}}}"#,
    )?)?;
    let ext_id = registered
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id in register_external_app_session response")?;
    assert_eq!(ext_id, 2);

    let upserted = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Render Monitor v2","pid":5150}}}"#,
    )?)?;
    assert_eq!(
        upserted.get("session_id").and_then(JsonValue::as_u64),
        Some(ext_id)
    );

    let attention = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{ext_id},"status":"needs_attention","subtitle":"Approval needed"}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        attention.get("status").and_then(JsonValue::as_str),
        Some("needs_attention")
    );
    assert_eq!(
        attention
            .get("unread_attention")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        attention
            .get("external_app")
            .and_then(|ext| ext.get("subtitle"))
            .and_then(JsonValue::as_str),
        Some("Approval needed")
    );

    let errored = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{ext_id},"status":"error","subtitle":"Connection lost"}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        errored.get("status").and_then(JsonValue::as_str),
        Some("error")
    );
    assert_eq!(
        errored
            .get("external_app")
            .and_then(|ext| ext.get("bundle_id"))
            .and_then(JsonValue::as_str),
        Some("com.example.render")
    );

    let stopped = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{ext_id},"status":"stopped","subtitle":""}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        stopped.get("status").and_then(JsonValue::as_str),
        Some("stopped")
    );
    assert_eq!(
        stopped
            .get("external_app")
            .and_then(|ext| ext.get("subtitle")),
        Some(&JsonValue::Null)
    );

    let rect = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{{"name":"get_session_stage_rect","arguments":{{"session_id":{ext_id}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        rect.get("session_id").and_then(JsonValue::as_u64),
        Some(ext_id)
    );
    assert_eq!(
        rect.get("selected").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        rect.get("mux_visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        rect.get("mux_frontmost").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        rect.get("native_fullscreen").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(rect.get("x").and_then(JsonValue::as_i64).is_some());
    assert!(rect.get("y").and_then(JsonValue::as_i64).is_some());
    assert!(rect.get("width").and_then(JsonValue::as_u64).is_some());
    assert!(rect.get("height").and_then(JsonValue::as_u64).is_some());

    let listed = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"list_sessions","arguments":{}}}"#,
    )?)?;
    let sessions = listed
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or("missing sessions array")?;
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].get("external_app"), Some(&JsonValue::Null));
    assert_eq!(
        sessions[1]
            .get("external_app")
            .and_then(|ext| ext.get("pid"))
            .and_then(JsonValue::as_u64),
        Some(5150)
    );

    let watch_line = owo_mux_core::encode_control_watch_stage_request(1, SessionId::new(ext_id));
    let parsed_watch = owo_mux_core::parse_control_watch_stage_request(&watch_line)
        .ok_or("expected watch_stage request to parse")?
        .map_err(|(_, err)| err)?;
    assert_eq!(parsed_watch.1, SessionId::new(ext_id));

    let borderless_cmd = ControlCommand::NavigateUi {
        target: owo_mux_core::UiNavigationTarget::BorderlessFullScreen { enabled: None },
    };
    let borderless_rt =
        ControlCommand::from_tool_call("navigate_ui", &borderless_cmd.to_wire_params())?;
    assert_eq!(borderless_cmd, borderless_rt);

    Ok(())
}

#[test]
fn configured_mux_apps_mcp_list_and_launch_enforce_tiers_and_focus_without_duplicate() -> TestResult
{
    let apps = owo_mux_core::parse_mux_apps_toml(
        r#"
[mux.apps.demo_viewer]
title = "Demo Viewer"
command = "/Applications/DemoViewer.app"
bundle_id = "com.example.demoviewer"
app_name = "Demo Viewer"
folder = "Apps"
dock = true
"#,
    )?;

    let mut sim_default = SimControlServer::new_with_local_session()?;
    sim_default.set_configured_apps(apps.clone());
    let mut default_server = McpServer::new(McpPolicy::with_orchestrate(false), sim_default);

    let listed = extract_tool_payload(&call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_configured_apps","arguments":{}}}"#,
    )?)?;
    let listed_apps = listed
        .get("apps")
        .and_then(JsonValue::as_array)
        .ok_or("missing apps array")?;
    assert_eq!(listed_apps.len(), 1);
    assert_eq!(
        listed_apps[0].get("id").and_then(JsonValue::as_str),
        Some("demo_viewer")
    );

    let denied = call_mcp(
        &mut default_server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"launch_configured_app","arguments":{"app_id":"demo_viewer"}}}"#,
    )?;
    assert_eq!(
        denied
            .get("error")
            .and_then(|err| err.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let mut sim_ctl = SimControlServer::new_with_local_session()?;
    sim_ctl.set_configured_apps(apps.clone());
    let ctl_req = owo_mux_core::encode_control_ctl_request(
        1,
        &ControlCommand::LaunchConfiguredApp {
            app_id: "demo_viewer".into(),
        },
    );
    let inside_pty_resp = owo_mux_core::handle_control_socket_line_with_health_and_origin(
        &ctl_req,
        McpPolicy {
            allow_orchestrate: false,
            deny_pty_descendants: true,
            ..McpPolicy::default()
        },
        owo_mux_core::ControlPeerOrigin::InsidePty {
            peer_pid: 400,
            pty_pid: 300,
        },
        || JsonValue::Null,
        |cmd| sim_ctl.execute(cmd),
    );
    let parsed_denied = parse_json(&inside_pty_resp)?;
    assert_eq!(
        parsed_denied
            .get("error")
            .and_then(|err| err.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let external_resp = owo_mux_core::handle_control_socket_line_with_health_and_origin(
        &ctl_req,
        McpPolicy::default(),
        owo_mux_core::ControlPeerOrigin::External,
        || JsonValue::Null,
        |cmd| sim_ctl.execute(cmd),
    );
    let parsed_ok = owo_mux_core::decode_control_socket_response(
        1,
        "launch_configured_app",
        CapabilityTier::Orchestrate,
        &external_resp,
    )?;
    let first_session_id = parsed_ok
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id")?;
    assert_eq!(
        parsed_ok.get("app_id").and_then(JsonValue::as_str),
        Some("demo_viewer")
    );
    assert_eq!(
        parsed_ok.get("launched").and_then(JsonValue::as_bool),
        Some(true)
    );

    let second_resp = owo_mux_core::handle_control_socket_line_with_health_and_origin(
        &ctl_req,
        McpPolicy::default(),
        owo_mux_core::ControlPeerOrigin::External,
        || JsonValue::Null,
        |cmd| sim_ctl.execute(cmd),
    );
    let parsed_focus = owo_mux_core::decode_control_socket_response(
        1,
        "launch_configured_app",
        CapabilityTier::Orchestrate,
        &second_resp,
    )?;
    assert_eq!(
        parsed_focus.get("session_id").and_then(JsonValue::as_u64),
        Some(first_session_id)
    );
    assert_eq!(
        parsed_focus.get("launched").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut sim_opt_in = SimControlServer::new_with_local_session()?;
    sim_opt_in.set_configured_apps(apps);
    let mut opt_in_server = McpServer::new(McpPolicy::with_orchestrate(true), sim_opt_in);
    let launched = extract_tool_payload(&call_mcp(
        &mut opt_in_server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"launch_configured_app","arguments":{"app_id":"demo_viewer"}}}"#,
    )?)?;
    assert_eq!(
        launched.get("launched").and_then(JsonValue::as_bool),
        Some(true)
    );

    let unknown = call_mcp(
        &mut opt_in_server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"launch_configured_app","arguments":{"app_id":"missing_app"}}}"#,
    )?;
    assert_eq!(
        unknown
            .get("result")
            .and_then(|res| res.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let invalid = call_mcp(
        &mut opt_in_server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"launch_configured_app","arguments":{"app_id":"Bad/Id"}}}"#,
    )?;
    assert_eq!(
        invalid
            .get("error")
            .and_then(|err| err.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );
    Ok(())
}

#[test]
fn adopt_and_release_external_app_mcp_and_fail_closed_pty_peer_ownership() -> TestResult {
    use owo_mux_core::{
        ActivePtyPidSnapshot, classify_peer_origin_with_session,
        handle_control_socket_line_with_health_origin_and_session,
    };
    use std::collections::{HashMap, HashSet};

    let mut sim = SimControlServer::new_with_local_session()?;
    let second_created = sim.execute(ControlCommand::CreateSession {
        host_id: None,
        title: Some("Shell Two".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: None,
        folder_id: None,
        activate: false,
    })?;
    let s1 = SessionId::new(1);
    let s2_raw = second_created
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing second session_id")?;
    let s2 = SessionId::new(s2_raw);

    let snapshot = ActivePtyPidSnapshot {
        root_pids: HashSet::from([1000, 1001, 1002]),
        session_by_root_pid: HashMap::from([(1001, s1), (1002, s2)]),
        helper_session_ids: HashSet::new(),
    };
    let tdev_map = HashMap::from([(0x1000_0001_u32, 1001_u32), (0x1000_0002_u32, 1002_u32)]);
    let (origin_s1, owner_s1) =
        classify_peer_origin_with_session(2001, None, &snapshot, &tdev_map, |pid| match pid {
            2001 => Some(1001),
            1001 => Some(1000),
            1000 => Some(1),
            _ => None,
        });
    assert_eq!(
        origin_s1,
        ControlPeerOrigin::InsidePty {
            peer_pid: 2001,
            pty_pid: 1001,
        }
    );
    assert_eq!(owner_s1, Some(s1));

    let (origin_tty_s2, owner_tty_s2) =
        classify_peer_origin_with_session(9999, Some(0x1000_0002), &snapshot, &tdev_map, |_| {
            Some(1)
        });
    assert_eq!(
        origin_tty_s2,
        ControlPeerOrigin::InsidePty {
            peer_pid: 9999,
            pty_pid: 1002,
        }
    );
    assert_eq!(owner_tty_s2, Some(s2));

    let adopt_s2_cmd = ControlCommand::RegisterExternalAppSession {
        title: "Hijack Attempt".into(),
        bundle_id: Some("com.example.app".into()),
        app_name: Some("App".into()),
        pid: Some(2001),
        surface: None,
        window_key: None,
        folder: None,
        adopt_session_id: Some(s2),
    };
    let hijack_line = encode_control_ctl_request(1, &adopt_s2_cmd);
    let mut dispatched = false;
    let restrictive_pty = McpPolicy {
        deny_pty_descendants: true,
        ..McpPolicy::default()
    };
    let hijack_resp = handle_control_socket_line_with_health_origin_and_session(
        &hijack_line,
        restrictive_pty,
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| {
            dispatched = true;
            sim.execute(cmd)
        },
    );
    assert!(
        !dispatched,
        "cross-session PTY adoption must fail before dispatch"
    );
    let hijack_err = parse_json(&hijack_resp)?;
    assert_eq!(
        hijack_err
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    assert!(
        hijack_err
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str)
            .is_some_and(|msg| msg.contains("permission denied")),
        "expected permission denied diagnostic, got {hijack_err:?}"
    );

    let unverified_resp = handle_control_socket_line_with_health_origin_and_session(
        &hijack_line,
        restrictive_pty,
        ControlPeerOrigin::Unverified,
        None,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    assert_eq!(
        parse_json(&unverified_resp)?
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let cross_status_line = encode_control_ctl_request(
        2,
        &ControlCommand::SetSessionStatus {
            session_id: s2,
            status: SessionStatus::Error,
            subtitle: None,
            indicator: None,
        },
    );
    let cross_status_resp = handle_control_socket_line_with_health_origin_and_session(
        &cross_status_line,
        restrictive_pty,
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    assert_eq!(
        parse_json(&cross_status_resp)?
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let cross_release_line = encode_control_ctl_request(
        3,
        &ControlCommand::ReleaseExternalAppSession { session_id: s2 },
    );
    let cross_release_resp = handle_control_socket_line_with_health_origin_and_session(
        &cross_release_line,
        restrictive_pty,
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    assert_eq!(
        parse_json(&cross_release_resp)?
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let adopt_own_cmd = ControlCommand::RegisterExternalAppSession {
        title: "Own Docked App".into(),
        bundle_id: Some("com.example.own".into()),
        app_name: Some("Own App".into()),
        pid: Some(2001),
        surface: None,
        window_key: None,
        folder: None,
        adopt_session_id: Some(s1),
    };
    let adopt_own_line = encode_control_ctl_request(4, &adopt_own_cmd);
    let adopt_own_resp = handle_control_socket_line_with_health_origin_and_session(
        &adopt_own_line,
        McpPolicy::default(),
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    let adopted_payload = decode_control_socket_response(
        4,
        "register_external_app_session",
        CapabilityTier::Customize,
        &adopt_own_resp,
    )?;
    assert_eq!(
        adopted_payload
            .get("session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        adopted_payload.get("adopted").and_then(JsonValue::as_bool),
        Some(true)
    );

    let own_status_line = encode_control_ctl_request(
        5,
        &ControlCommand::SetSessionStatus {
            session_id: s1,
            status: SessionStatus::NeedsAttention,
            subtitle: Some("Ready".into()),
            indicator: None,
        },
    );
    let own_status_resp = handle_control_socket_line_with_health_origin_and_session(
        &own_status_line,
        McpPolicy::default(),
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    let own_status_payload = decode_control_socket_response(
        5,
        "set_session_status",
        CapabilityTier::Customize,
        &own_status_resp,
    )?;
    assert_eq!(
        own_status_payload.get("status").and_then(JsonValue::as_str),
        Some("needs_attention")
    );

    let own_release_line = encode_control_ctl_request(
        6,
        &ControlCommand::ReleaseExternalAppSession { session_id: s1 },
    );
    let own_release_resp = handle_control_socket_line_with_health_origin_and_session(
        &own_release_line,
        McpPolicy::default(),
        origin_s1,
        owner_s1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    );
    let own_release_payload = decode_control_socket_response(
        6,
        "release_external_app_session",
        CapabilityTier::Customize,
        &own_release_resp,
    )?;
    assert_eq!(
        own_release_payload
            .get("session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        own_release_payload
            .get("released")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        own_release_payload
            .get("closed")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut mcp_server = McpServer::new(McpPolicy::default(), sim);
    let mcp_adopted = extract_tool_payload(&call_mcp(
        &mut mcp_server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{{"name":"register_external_app_session","arguments":{{"title":"MCP Docked","app_name":"MCP App","pid":6001,"adopt_session_id":{s2_raw}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        mcp_adopted.get("session_id").and_then(JsonValue::as_u64),
        Some(s2_raw)
    );
    assert_eq!(
        mcp_adopted.get("adopted").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mcp_released = extract_tool_payload(&call_mcp(
        &mut mcp_server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{{"name":"release_external_app_session","arguments":{{"session_id":{s2_raw}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        mcp_released.get("released").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        mcp_released.get("closed").and_then(JsonValue::as_bool),
        Some(false)
    );

    let pure_reg = extract_tool_payload(&call_mcp(
        &mut mcp_server,
        r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Pure External","app_name":"Pure Tool","pid":6002}}}"#,
    )?)?;
    let pure_id = pure_reg
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing pure session_id")?;
    assert_eq!(
        pure_reg.get("adopted").and_then(JsonValue::as_bool),
        Some(false)
    );

    let pure_released = extract_tool_payload(&call_mcp(
        &mut mcp_server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{{"name":"release_external_app_session","arguments":{{"session_id":{pure_id}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        pure_released.get("released").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        pure_released.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );
    Ok(())
}

fn json_args(pairs: &[(&str, JsonValue)]) -> JsonValue {
    JsonValue::Object(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect(),
    )
}

fn tool_error_text(response: &JsonValue) -> Option<String> {
    if let Some(message) = response
        .get("error")
        .and_then(|err| err.get("message"))
        .and_then(JsonValue::as_str)
    {
        return Some(message.to_string());
    }
    let result = response.get("result")?;
    if result.get("isError").and_then(JsonValue::as_bool) != Some(true) {
        return None;
    }
    result
        .get("content")
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

#[test]
fn gpui_only_settings_fields_round_trip_validate_and_report_in_sim() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let initial =
        extract_tool_payload(&call_tool(&mut server, 1, "get_settings", json_args(&[]))?)?;
    assert_eq!(
        initial.get("speak_tab_mode").and_then(JsonValue::as_str),
        Some("auto")
    );
    assert_eq!(
        initial
            .get("control_tile_hidden")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(initial.get("active_local_pack_id"), Some(&JsonValue::Null));
    assert_eq!(
        initial
            .get("installed_addons")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );

    let args = json_args(&[
        ("speak_tab_mode", JsonValue::String("hidden".into())),
        ("control_tile_hidden", JsonValue::Bool(true)),
    ]);
    let cmd = ControlCommand::from_tool_call("update_settings", &args)?;
    assert_eq!(cmd.tier(), CapabilityTier::Customize);
    assert_eq!(
        cmd,
        ControlCommand::from_tool_call("update_settings", &cmd.to_wire_params())?
    );
    let updated = extract_tool_payload(&call_tool(&mut server, 2, "update_settings", args)?)?;
    assert_eq!(
        updated.get("speak_tab_mode").and_then(JsonValue::as_str),
        Some("hidden")
    );
    assert_eq!(
        updated
            .get("control_tile_hidden")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let state = extract_tool_payload(&call_tool(&mut server, 3, "get_state", json_args(&[]))?)?;
    let settings = state.get("settings").ok_or("missing get_state.settings")?;
    assert_eq!(
        settings.get("speak_tab_mode").and_then(JsonValue::as_str),
        Some("hidden")
    );
    assert_eq!(
        settings
            .get("control_tile_hidden")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    for bad in [
        json_args(&[("speak_tab_mode", JsonValue::String("sometimes".into()))]),
        json_args(&[("control_tile_hidden", JsonValue::String("yes".into()))]),
        json_args(&[("local_buddy_pack", JsonValue::String("../../etc".into()))]),
        json_args(&[("local_buddy_pack", JsonValue::String("/abs/pack".into()))]),
        json_args(&[
            ("local_buddy_pack", JsonValue::String("retro".into())),
            ("custom_buddy_id", JsonValue::String("mine".into())),
        ]),
    ] {
        assert!(
            ControlCommand::from_tool_call("update_settings", &bad).is_err(),
            "expected rejection for {}",
            bad.to_json_string()
        );
    }

    let unknown_pack = call_tool(
        &mut server,
        4,
        "update_settings",
        json_args(&[("local_buddy_pack", JsonValue::String("not-a-pack".into()))]),
    )?;
    assert!(tool_error_text(&unknown_pack).is_some());
    Ok(())
}

#[test]
fn remote_host_and_addon_tools_validate_confirm_and_execute_in_sim() -> TestResult {
    let mut default_server = McpServer::new(
        McpPolicy::with_orchestrate(false),
        SimControlServer::new_with_local_session()?,
    );
    let denied = call_tool(
        &mut default_server,
        1,
        "add_remote_host",
        json_args(&[
            ("host_id", JsonValue::String("devbox".into())),
            ("ssh_alias", JsonValue::String("devbox".into())),
        ]),
    )?;
    assert!(
        tool_error_text(&denied).is_some(),
        "default policy must deny add_remote_host"
    );

    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let add_args = json_args(&[
        ("host_id", JsonValue::String("devbox".into())),
        ("ssh_alias", JsonValue::String("me@devbox.lan".into())),
        ("label", JsonValue::String("Dev Box".into())),
        ("tmux_session", JsonValue::String("owo".into())),
        (
            "default_working_directory",
            JsonValue::String("~/src".into()),
        ),
    ]);
    let add_cmd = ControlCommand::from_tool_call("add_remote_host", &add_args)?;
    assert_eq!(add_cmd.tier(), CapabilityTier::Orchestrate);
    assert_eq!(
        add_cmd,
        ControlCommand::from_tool_call("add_remote_host", &add_cmd.to_wire_params())?
    );
    assert_eq!(
        tool_tier_by_name("add_remote_host"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("remove_remote_host"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("manage_addon"),
        Some(CapabilityTier::Orchestrate)
    );

    for (field, bad) in [
        ("host_id", "../devbox"),
        ("host_id", "-devbox"),
        ("ssh_alias", "-oProxyCommand=touch"),
        ("ssh_alias", "devbox;rm"),
        ("ssh_alias", "dev box"),
        ("ssh_alias", "$(whoami)"),
        ("tmux_session", "owo;reboot"),
        ("default_working_directory", "src\n"),
        ("default_working_directory", "relative/dir"),
    ] {
        let mut pairs = vec![
            ("host_id", JsonValue::String("devbox".into())),
            ("ssh_alias", JsonValue::String("devbox".into())),
        ];
        pairs.retain(|(key, _)| *key != field);
        pairs.push((field, JsonValue::String(bad.into())));
        assert!(
            ControlCommand::from_tool_call("add_remote_host", &json_args(&pairs)).is_err(),
            "expected rejection for {field}={bad:?}"
        );
    }

    extract_tool_payload(&call_tool(
        &mut server,
        2,
        "add_remote_host",
        add_args.clone(),
    )?)?;
    let has_host = |state: &JsonValue, id: &str| {
        state
            .get("hosts")
            .and_then(JsonValue::as_array)
            .is_some_and(|hosts| {
                hosts
                    .iter()
                    .any(|host| host.get("id").and_then(JsonValue::as_str) == Some(id))
            })
    };
    let state = extract_tool_payload(&call_tool(&mut server, 3, "get_state", json_args(&[]))?)?;
    assert!(has_host(&state, "devbox"));
    let duplicate = call_tool(&mut server, 4, "add_remote_host", add_args)?;
    assert!(tool_error_text(&duplicate).is_some());

    let no_confirm = json_args(&[("host_id", JsonValue::String("devbox".into()))]);
    assert!(ControlCommand::from_tool_call("remove_remote_host", &no_confirm).is_err());
    let false_confirm = json_args(&[
        ("host_id", JsonValue::String("devbox".into())),
        ("confirm", JsonValue::Bool(false)),
    ]);
    assert!(ControlCommand::from_tool_call("remove_remote_host", &false_confirm).is_err());
    let remove_args = json_args(&[
        ("host_id", JsonValue::String("devbox".into())),
        ("confirm", JsonValue::Bool(true)),
    ]);
    let remove_cmd = ControlCommand::from_tool_call("remove_remote_host", &remove_args)?;
    assert_eq!(
        remove_cmd,
        ControlCommand::from_tool_call("remove_remote_host", &remove_cmd.to_wire_params())?
    );
    extract_tool_payload(&call_tool(
        &mut server,
        5,
        "remove_remote_host",
        remove_args.clone(),
    )?)?;
    let state = extract_tool_payload(&call_tool(&mut server, 6, "get_state", json_args(&[]))?)?;
    assert!(!has_host(&state, "devbox"));
    let missing = call_tool(&mut server, 7, "remove_remote_host", remove_args)?;
    assert!(tool_error_text(&missing).is_some());
    let local = call_tool(
        &mut server,
        8,
        "remove_remote_host",
        json_args(&[
            ("host_id", JsonValue::String("local".into())),
            ("confirm", JsonValue::Bool(true)),
        ]),
    )?;
    assert!(tool_error_text(&local).is_some());

    let install = json_args(&[
        ("addon", JsonValue::String("speak".into())),
        ("action", JsonValue::String("install".into())),
    ]);
    let install_cmd = ControlCommand::from_tool_call("manage_addon", &install)?;
    assert_eq!(
        install_cmd,
        ControlCommand::from_tool_call("manage_addon", &install_cmd.to_wire_params())?
    );
    extract_tool_payload(&call_tool(&mut server, 9, "manage_addon", install)?)?;
    let installed = |payload: &JsonValue| -> Vec<String> {
        payload
            .get("installed_addons")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let settings =
        extract_tool_payload(&call_tool(&mut server, 10, "get_settings", json_args(&[]))?)?;
    assert_eq!(installed(&settings), vec!["speak".to_string()]);

    for bad in [
        json_args(&[
            ("addon", JsonValue::String("speak".into())),
            ("action", JsonValue::String("uninstall".into())),
        ]),
        json_args(&[
            ("addon", JsonValue::String("speak; rm -rf ~".into())),
            ("action", JsonValue::String("install".into())),
        ]),
        json_args(&[
            ("addon", JsonValue::String("speak".into())),
            ("action", JsonValue::String("upgrade".into())),
        ]),
    ] {
        assert!(
            ControlCommand::from_tool_call("manage_addon", &bad).is_err(),
            "expected rejection for {}",
            bad.to_json_string()
        );
    }
    let uninstall = json_args(&[
        ("addon", JsonValue::String("speak".into())),
        ("action", JsonValue::String("uninstall".into())),
        ("confirm", JsonValue::Bool(true)),
    ]);
    let uninstall_cmd = ControlCommand::from_tool_call("manage_addon", &uninstall)?;
    assert_eq!(
        uninstall_cmd,
        ControlCommand::from_tool_call("manage_addon", &uninstall_cmd.to_wire_params())?
    );
    extract_tool_payload(&call_tool(&mut server, 11, "manage_addon", uninstall)?)?;
    let settings =
        extract_tool_payload(&call_tool(&mut server, 12, "get_settings", json_args(&[]))?)?;
    assert!(installed(&settings).is_empty());
    Ok(())
}

#[test]
fn ambient_picker_navigation_opens_and_closes_built_in_ambient_webview_session()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = McpServer::new(
        McpPolicy::with_orchestrate(true),
        SimControlServer::new_with_local_session()?,
    );
    let nav = |server: &mut McpServer<SimControlServer>, id: i64, action: &str| {
        extract_tool_payload(&call_tool(
            server,
            id,
            "navigate_ui",
            json_args(&[
                ("target", JsonValue::String("ambient_picker".into())),
                ("action", JsonValue::String(action.into())),
            ]),
        )?)
    };

    let open_first = nav(&mut server, 1, "open")?;
    assert_eq!(
        open_first
            .get("ui")
            .and_then(|u| u.get("ambient_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let ambient_sessions_after_first = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::Ambient))
        .count();
    assert_eq!(ambient_sessions_after_first, 1);

    // Second open focuses the existing singleton session without duplicating it.
    let open_second = nav(&mut server, 2, "open")?;
    assert_eq!(
        open_second
            .get("ui")
            .and_then(|u| u.get("ambient_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let ambient_sessions_after_second = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::Ambient))
        .count();
    assert_eq!(ambient_sessions_after_second, 1);

    let close_res = nav(&mut server, 3, "close")?;
    assert_eq!(
        close_res
            .get("ui")
            .and_then(|u| u.get("ambient_picker_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let ambient_sessions_after_close = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::Ambient))
        .count();
    assert_eq!(ambient_sessions_after_close, 0);
    Ok(())
}

#[test]
fn navigate_ui_session_tracker_opens_and_closes_built_in_webview_session() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let nav = |server: &mut McpServer<SimControlServer>, id: i64, action: &str| {
        let mut args = BTreeMap::new();
        args.insert("target".into(), JsonValue::String("session_tracker".into()));
        args.insert("action".into(), JsonValue::String(action.into()));
        extract_tool_payload(&call_tool(
            server,
            id,
            "navigate_ui",
            JsonValue::Object(args),
        )?)
    };

    let open_first = nav(&mut server, 1, "open")?;
    assert_eq!(
        open_first
            .get("ui")
            .and_then(|u| u.get("session_tracker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let tracker_sessions_after_first = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::SessionTracker))
        .count();
    assert_eq!(tracker_sessions_after_first, 1);

    // Second open focuses the existing singleton session without duplicating it.
    let open_second = nav(&mut server, 2, "open")?;
    assert_eq!(
        open_second
            .get("ui")
            .and_then(|u| u.get("session_tracker_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let tracker_sessions_after_second = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::SessionTracker))
        .count();
    assert_eq!(tracker_sessions_after_second, 1);

    let close_res = nav(&mut server, 3, "close")?;
    assert_eq!(
        close_res
            .get("ui")
            .and_then(|u| u.get("session_tracker_open"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let tracker_sessions_after_close = server
        .backend()
        .runtime()
        .controller()
        .sessions()
        .iter()
        .filter(|s| s.built_in_webview == Some(owo_mux_core::MuxBuiltInSurface::SessionTracker))
        .count();
    assert_eq!(tracker_sessions_after_close, 0);
    Ok(())
}

#[test]
fn external_app_surface_session_mcp_upsert_validation_and_focus_routing() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::default(), sim);

    let printer_a = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bambu X1C","surface":"print/jobs","folder":"Printers"}}}"#,
    )?)?;
    let printer_a_id = printer_a
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id for printer A")?;

    let printer_b = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Prusa MK4","surface":"print/jobs","folder":"Printers"}}}"#,
    )?)?;
    let printer_b_id = printer_b
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id for printer B")?;
    assert_ne!(printer_a_id, printer_b_id);

    let upserted_a = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bambu X1C","surface":"print/jobs"}}}"#,
    )?)?;
    assert_eq!(
        upserted_a.get("session_id").and_then(JsonValue::as_u64),
        Some(printer_a_id)
    );

    for bad_req in [
        r#"{"jsonrpc":"2.0","id":103,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bad","surface":"bogus"}}}"#,
        r#"{"jsonrpc":"2.0","id":104,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bad","surface":"print/../secret"}}}"#,
        r#"{"jsonrpc":"2.0","id":105,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bad","surface":"print/"}}}"#,
        r#"{"jsonrpc":"2.0","id":106,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Conflict","surface":"print","pid":4242}}}"#,
        r#"{"jsonrpc":"2.0","id":107,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Conflict","surface":"print","bundle_id":"com.example.tool"}}}"#,
        r#"{"jsonrpc":"2.0","id":108,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Conflict","surface":"print","app_name":"Tool"}}}"#,
    ] {
        let resp = call_mcp(&mut server, bad_req)?;
        assert!(
            resp.get("error").is_some(),
            "expected error for invalid request {bad_req}, got {resp:?}"
        );
    }

    let _ = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":109,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{printer_a_id},"status":"needs_attention","subtitle":"Filament runout"}}}}}}"#
        ),
    )?)?;
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .session(SessionId::new(printer_a_id))
            .is_some_and(|s| s.unread_attention)
    );

    let focused_a = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":110,"method":"tools/call","params":{{"name":"focus_session","arguments":{{"session_id":{printer_a_id}}}}}}}"#
        ),
    )?)?;
    let webview_id = focused_a
        .get("active_session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing active_session_id")?;
    assert_ne!(webview_id, printer_a_id);
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .session(SessionId::new(printer_a_id))
            .is_some_and(|s| !s.unread_attention)
    );
    let expected_target =
        owo_mux_core::OwOUiWebViewTarget::new(owo_mux_core::OwOUiSurface::Print, Some("jobs"))?;
    assert_eq!(
        server
            .backend()
            .runtime()
            .controller()
            .session(SessionId::new(webview_id))
            .and_then(|s| s.webview.as_ref()),
        Some(&expected_target)
    );

    let focused_b = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":111,"method":"tools/call","params":{{"name":"focus_session","arguments":{{"session_id":{printer_b_id}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        focused_b
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(webview_id)
    );

    let _ = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":112,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{printer_a_id},"status":"running"}}}}}}"#
        ),
    )?)?;
    let _ = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":113,"method":"tools/call","params":{{"name":"set_session_status","arguments":{{"session_id":{printer_b_id},"status":"needs_attention","subtitle":"Bed thermal alert"}}}}}}"#
        ),
    )?)?;
    let jumped = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":114,"method":"tools/call","params":{"name":"focus_next_attention","arguments":{}}}"#,
    )?)?;
    assert_eq!(
        jumped.get("active_session_id").and_then(JsonValue::as_u64),
        Some(webview_id)
    );
    assert!(
        server
            .backend()
            .runtime()
            .controller()
            .session(SessionId::new(printer_b_id))
            .is_some_and(|s| !s.unread_attention)
    );

    let listed = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":112,"method":"tools/call","params":{"name":"list_sessions","arguments":{}}}"#,
    )?)?;
    let sessions = listed
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or("missing sessions array")?;
    assert!(sessions.iter().any(|s| {
        s.get("session_id").and_then(JsonValue::as_u64) == Some(printer_a_id)
            && s.get("external_app")
                .and_then(|ext| ext.get("surface"))
                .and_then(JsonValue::as_str)
                == Some("print/jobs")
    }));
    Ok(())
}

#[test]
fn pillar5_canonical_owo_mux_wire_names_and_backwards_compat_aliases() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let list_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )?;
    let tools = list_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools array")?;
    assert!(!tools.is_empty());
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(JsonValue::as_str)
            .ok_or("missing tool name")?;
        assert!(
            name.starts_with(owo_mux_core::MCP_TOOL_PREFIX),
            "every advertised MCP wire name must start with owo_mux_: got {name}"
        );
    }

    let canonical_state = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"owo_mux_get_state","arguments":{}}}"#,
    )?)?;
    assert!(canonical_state.get("sessions").is_some());

    let legacy_state = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_state","arguments":{}}}"#,
    )?)?;
    assert!(legacy_state.get("sessions").is_some());

    let socket_list = owo_mux_core::parse_json(&owo_mux_core::handle_control_socket_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
        McpPolicy::default(),
        |_cmd| Err(ControlError::ExecutionFailed("should not dispatch".into())),
    ))?;
    let socket_tools = socket_list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing control.sock tools/list array")?;
    assert!(socket_tools.iter().all(|t| {
        t.get("name")
            .and_then(JsonValue::as_str)
            .is_some_and(|n| n.starts_with("owo_mux_"))
    }));

    Ok(())
}

#[test]
fn pillar5_mcp_policy_toml_fail_closed_parsing_and_permission_checks() -> TestResult {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let tmp_dir = std::env::temp_dir().join(format!(
        "owo-mux-policy-test-{}",
        owo_mux_core::current_epoch_ms()
    ));
    fs::create_dir_all(&tmp_dir)?;

    let missing_path = tmp_dir.join("does-not-exist.toml");
    assert_eq!(
        owo_mux_core::load_mcp_policy_from_path(&missing_path),
        owo_mux_core::McpPolicyLoadOutcome::Missing
    );

    let policy_path = tmp_dir.join("mcp-policy.toml");
    let valid_toml = "\
schema_version = 1
default_action = \"off\"
fail_closed_on_invalid = true
immutable_via_mcp = true

[services.mux]
mode = \"prompt-user\"
allow_orchestrate = false
deny_pty_descendants = true
verify_peer_token = true

[services.control]
mode = \"prompt-user\"
require_approval_for_writes = true
";
    fs::write(&policy_path, valid_toml)?;
    #[cfg(unix)]
    fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600))?;

    let loaded = owo_mux_core::load_mcp_policy_from_path(&policy_path);
    match &loaded {
        owo_mux_core::McpPolicyLoadOutcome::Loaded(file) => {
            assert_eq!(file.schema_version, 1);
            assert_eq!(file.default_action, owo_mux_core::McpPolicyTier::Off);
            assert_eq!(file.mux_mode, owo_mux_core::McpPolicyTier::PromptUser);
            assert!(!file.allow_orchestrate);
            assert!(file.deny_pty_descendants);
            assert!(file.verify_peer_token);
        }
        other => return Err(format!("expected Loaded, got {other:?}").into()),
    }

    let effective = McpPolicy::from_policy_file(&loaded, None, None);
    assert_eq!(effective.tier, owo_mux_core::McpPolicyTier::PromptUser);
    assert!(effective.prompt_user_staging);
    assert_eq!(
        effective.evaluate_tier(CapabilityTier::Read),
        owo_mux_core::McpPolicyDecision::Allow
    );
    assert_eq!(
        effective.evaluate_tier(CapabilityTier::Customize),
        owo_mux_core::McpPolicyDecision::PromptUser
    );
    assert_eq!(
        effective.evaluate_tier(CapabilityTier::Orchestrate),
        owo_mux_core::McpPolicyDecision::PromptUser
    );

    #[cfg(unix)]
    {
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o644))?;
        let bad_mode = owo_mux_core::load_mcp_policy_from_path(&policy_path);
        assert!(
            matches!(
                bad_mode,
                owo_mux_core::McpPolicyLoadOutcome::FailedClosed { .. }
            ),
            "0644 mcp-policy.toml must fail closed"
        );
        let failed_policy = McpPolicy::from_policy_file(&bad_mode, Some(true), Some(true));
        assert_eq!(failed_policy.tier, owo_mux_core::McpPolicyTier::Off);
        assert!(!failed_policy.allow_orchestrate);
        assert_eq!(
            failed_policy.evaluate_tier(CapabilityTier::Read),
            owo_mux_core::McpPolicyDecision::Deny
        );

        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600))?;
        let link_path = tmp_dir.join("symlink-policy.toml");
        std::os::unix::fs::symlink(&policy_path, &link_path)?;
        let symlink_outcome = owo_mux_core::load_mcp_policy_from_path(&link_path);
        assert!(
            matches!(
                symlink_outcome,
                owo_mux_core::McpPolicyLoadOutcome::FailedClosed { .. }
            ),
            "symlinked mcp-policy.toml must fail closed"
        );
    }

    for malformed in [
        "schema_version = 2\ndefault_action = \"off\"\n",
        "schema_version = 1\ndefault_action = \"invalid\"\n",
        "schema_version = 1\ndefault_action = \"off\"\nfail_closed_on_invalid = false\n",
        "schema_version = 1\ndefault_action = \"off\"\nimmutable_via_mcp = false\n",
        "schema_version = 1\ndefault_action = \"off\"\n[services.mux]\nmode = \"allow\"\nunknown_key = true\n",
        "schema_version = 1\ndefault_action = \"off\"\n[services]\nmux.mode = \"off\"\n",
        "schema_version = 1\ndefault_action = \"off\"\n[services.mux]\nmode = \"allow\"\n[services.mux]\nmode = \"off\"\n",
        "schema_version = 1\ndefault_action = \"off\"\n[services.control]\nmode = \"unterminated\n",
        "not valid toml line without equals",
    ] {
        assert!(
            owo_mux_core::parse_mcp_policy_toml(malformed).is_err(),
            "malformed policy must fail closed: {malformed}"
        );
    }

    let policy_no_orch = McpPolicy::from_policy_file(&loaded, None, Some(true));
    assert!(
        !policy_no_orch.allow_orchestrate,
        "mcp-policy.toml allow_orchestrate = false must take precedence over legacy mux.toml"
    );

    let off_policy = McpPolicy::with_tier(owo_mux_core::McpPolicyTier::Off, false);
    let ctl_read_resp = owo_mux_core::parse_json(
        &owo_mux_core::handle_control_socket_line_with_health_and_origin(
            r#"{"jsonrpc":"2.0","id":10,"method":"ctl/call","params":{"name":"get_state","arguments":{}}}"#,
            off_policy,
            ControlPeerOrigin::InsidePty {
                peer_pid: 4242,
                pty_pid: 4200,
            },
            || JsonValue::Object(BTreeMap::new()),
            |_cmd| Ok(JsonValue::Bool(true)),
        ),
    )?;
    assert_eq!(
        ctl_read_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED),
        "ctl/call must enforce McpPolicyTier::Off"
    );

    let orch_policy = McpPolicy {
        deny_pty_descendants: true,
        ..McpPolicy::with_tier(owo_mux_core::McpPolicyTier::Allow, true)
    };
    let pty_orch_resp = owo_mux_core::parse_json(
        &owo_mux_core::handle_control_socket_line_with_health_and_origin(
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"pty-blocked"}}}"#,
            orch_policy,
            ControlPeerOrigin::InsidePty {
                peer_pid: 4242,
                pty_pid: 4200,
            },
            || JsonValue::Object(BTreeMap::new()),
            |_cmd| Ok(JsonValue::Bool(true)),
        ),
    )?;
    assert_eq!(
        pty_orch_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED),
        "deny_pty_descendants=true must block orchestrate tools/call from inside a Mux PTY"
    );

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}

#[test]
fn pillar5_prompt_user_stages_micro_approval_cards_and_fails_closed_on_cancel() -> TestResult {
    let sim = SimControlServer::new_with_local_session()?;
    let policy = McpPolicy::with_tier(owo_mux_core::McpPolicyTier::Allow, false);
    let mut server = McpServer::new(policy, sim);

    let list_resp = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )?;
    let tool_names: Vec<&str> = list_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools")?
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert!(tool_names.contains(&"owo_mux_request_orchestrate"));
    assert!(tool_names.contains(&"owo_mux_get_approval"));
    assert!(tool_names.contains(&"owo_mux_create_session"));

    let staged_send = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"owo_mux_send_keys","arguments":{"session_id":1,"text":"echo hi","enter":true}}}"#,
    )?)?;
    assert_eq!(
        staged_send.get("status").and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    assert_eq!(
        staged_send
            .get("can_agent_self_approve")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        staged_send.get("ui_surface").and_then(JsonValue::as_str),
        Some("approve")
    );
    let send_approval_id = staged_send
        .get("approval_id")
        .and_then(JsonValue::as_str)
        .ok_or("missing approval_id")?
        .to_string();

    let polled = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"owo_mux_get_approval","arguments":{{"approval_id":"{send_approval_id}"}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        polled.get("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    assert_eq!(
        polled
            .get("can_agent_self_approve")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let denied =
        server.resolve_approval(&send_approval_id, owo_mux_core::ApprovalDecision::Deny)?;
    assert!(denied.is_none());
    assert!(
        server
            .resolve_approval(&send_approval_id, owo_mux_core::ApprovalDecision::Approve)
            .is_err()
    );

    let staged_orch = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"owo_mux_request_orchestrate","arguments":{"reason":"Run parallel worker pane"}}}"#,
    )?)?;
    assert_eq!(
        staged_orch.get("status").and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    let orch_approval_id = staged_orch
        .get("approval_id")
        .and_then(JsonValue::as_str)
        .ok_or("missing orch approval_id")?
        .to_string();
    assert!(!server.policy().allow_orchestrate);

    let approved =
        server.resolve_approval(&orch_approval_id, owo_mux_core::ApprovalDecision::Approve)?;
    assert!(approved.is_some());
    assert!(server.policy().allow_orchestrate);

    let direct_create = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"approved-worker"}}}"#,
    )?)?;
    assert!(direct_create.get("session_id").is_some());

    let mut read_only_server = McpServer::new(
        McpPolicy::with_tier(owo_mux_core::McpPolicyTier::ReadOnly, true),
        SimControlServer::new_with_local_session()?,
    );
    let ro_list = call_mcp(
        &mut read_only_server,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/list"}"#,
    )?;
    let ro_names: Vec<&str> = ro_list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing ro tools")?
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert!(ro_names.contains(&"owo_mux_get_state"));
    assert!(!ro_names.contains(&"owo_mux_set_theme"));
    assert!(!ro_names.contains(&"owo_mux_create_session"));

    let mut off_server = McpServer::new(
        McpPolicy::with_tier(owo_mux_core::McpPolicyTier::Off, true),
        SimControlServer::new_with_local_session()?,
    );
    let off_list = call_mcp(
        &mut off_server,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#,
    )?;
    assert_eq!(
        off_list
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(0)
    );
    let off_call = call_mcp(
        &mut off_server,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"owo_mux_get_state","arguments":{}}}"#,
    )?;
    assert_eq!(
        off_call
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    Ok(())
}

#[test]
fn helper_pty_origin_classification_isolates_helper_from_normal_pty_siblings() {
    use owo_mux_core::{
        ActivePtyPidSnapshot, ControlPeerOrigin, classify_peer_origin_with_session,
    };

    let helper_session = SessionId::new(10);
    let normal_session = SessionId::new(11);
    let mut snapshot = ActivePtyPidSnapshot {
        root_pids: HashSet::from([1010, 1011]),
        session_by_root_pid: HashMap::from([(1010, helper_session), (1011, normal_session)]),
        helper_session_ids: HashSet::from([helper_session]),
    };
    let tdev_to_root_pid = HashMap::from([(555, 1010), (556, 1011)]);
    let parents = HashMap::from([(2010, 1010), (2011, 1011), (3000, 1)]);

    assert_eq!(
        classify_peer_origin_with_session(2010, None, &snapshot, &tdev_to_root_pid, |pid| {
            parents.get(&pid).copied()
        }),
        (
            ControlPeerOrigin::HelperPty {
                peer_pid: 2010,
                pty_pid: 1010,
                session_id: helper_session,
            },
            Some(helper_session),
        )
    );
    assert_eq!(
        classify_peer_origin_with_session(9999, Some(555), &snapshot, &tdev_to_root_pid, |_| None),
        (
            ControlPeerOrigin::HelperPty {
                peer_pid: 9999,
                pty_pid: 1010,
                session_id: helper_session,
            },
            Some(helper_session),
        )
    );
    assert_eq!(
        classify_peer_origin_with_session(2011, None, &snapshot, &tdev_to_root_pid, |pid| {
            parents.get(&pid).copied()
        }),
        (
            ControlPeerOrigin::InsidePty {
                peer_pid: 2011,
                pty_pid: 1011,
            },
            Some(normal_session),
        )
    );
    assert_eq!(
        classify_peer_origin_with_session(3000, None, &snapshot, &tdev_to_root_pid, |pid| {
            parents.get(&pid).copied()
        }),
        (ControlPeerOrigin::External, None)
    );

    snapshot.helper_session_ids.clear();
    assert_eq!(
        classify_peer_origin_with_session(2010, None, &snapshot, &tdev_to_root_pid, |pid| {
            parents.get(&pid).copied()
        }),
        (
            ControlPeerOrigin::InsidePty {
                peer_pid: 2010,
                pty_pid: 1010,
            },
            Some(helper_session),
        )
    );
}

#[test]
fn helper_pty_routes_orchestrate_through_micro_approval_while_normal_pty_stays_denied()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        ControlPeerOrigin, McpApprovalQueue, McpPolicyTier,
        handle_control_socket_line_with_approvals,
    };
    use std::sync::Mutex;

    let mut sim = SimControlServer::new_with_local_session()?;
    let helper_id = SessionId::new(1);
    let helper_origin = ControlPeerOrigin::HelperPty {
        peer_pid: 4200,
        pty_pid: 4100,
        session_id: helper_id,
    };
    let normal_origin = ControlPeerOrigin::InsidePty {
        peer_pid: 5200,
        pty_pid: 5100,
    };
    let default_policy = McpPolicy {
        allow_orchestrate: false,
        deny_pty_descendants: true,
        ..McpPolicy::default()
    };
    let approvals = Mutex::new(McpApprovalQueue::new());
    let mut staged_cards = Vec::new();

    // 1. Normal coding-agent PTY remains strictly blocked (capability_denied) on tools/call and ctl/call.
    let normal_tools_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"rogue"}}}"#,
        default_policy,
        normal_origin,
        Some(SessionId::new(2)),
        &approvals,
        |card| staged_cards.push(card.id.clone()),
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        normal_tools_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED),
        "normal coding-agent PTY must remain fail-closed on tools/call create_session"
    );
    let normal_ctl_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":2,"method":"ctl/call","params":{"name":"owo_mux_send_keys","arguments":{"session_id":1,"text":"ls"}}}"#,
        default_policy,
        normal_origin,
        Some(SessionId::new(2)),
        &approvals,
        |card| staged_cards.push(card.id.clone()),
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        normal_ctl_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED),
        "normal coding-agent PTY must remain fail-closed on ctl/call send_keys"
    );
    assert!(staged_cards.is_empty());

    // 2. Helper PTY sees orchestrate & customize tools in tools/list.
    let helper_list = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        default_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    let helper_tools: Vec<&str> = helper_list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing helper tools list")?
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert!(helper_tools.contains(&"owo_mux_create_session"));
    assert!(helper_tools.contains(&"owo_mux_rename_session"));
    assert!(helper_tools.contains(&"owo_mux_open_ui_surface"));
    assert!(helper_tools.contains(&"owo_mux_set_theme"));

    // 3. Helper PTY calling create_session stages a Pillar 5 Micro-Approval Card instead of capability_denied.
    let helper_create_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"worker-1"}}}"#,
        default_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |card| staged_cards.push(card.id.clone()),
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        helper_create_reply
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    assert_eq!(staged_cards.len(), 1);

    // 4. Helper PTY calling ctl/call create_session also routes through Micro-Approval staging.
    let helper_ctl_create_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":5,"method":"ctl/call","params":{"name":"owo_mux_create_session","arguments":{"title":"worker-2"}}}"#,
        default_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |card| staged_cards.push(card.id.clone()),
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        helper_ctl_create_reply
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    assert_eq!(staged_cards.len(), 2);

    // 5. Helper PTY customize actions (rename_session, open_ui_surface speak, set_theme midnight) execute directly.
    let rename_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"owo_mux_rename_session","arguments":{"session_id":1,"title":"Agent Alpha"}}}"#,
        default_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        rename_reply
            .get("result")
            .and_then(|r| r.get("title"))
            .and_then(JsonValue::as_str),
        Some("Agent Alpha")
    );

    let theme_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"owo_mux_set_theme","arguments":{"preset":"midnight"}}}"#,
        default_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert!(theme_reply.get("result").is_some());

    // 6. With allow_orchestrate=true & deny_pty_descendants=true, Helper PTY executes create_session directly
    //    while normal InsidePty is STILL blocked by deny_pty_descendants=true.
    let orch_policy = McpPolicy {
        deny_pty_descendants: true,
        ..McpPolicy::with_orchestrate(true)
    };
    let helper_direct = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"worker-direct"}}}"#,
        orch_policy,
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert!(
        helper_direct
            .get("result")
            .and_then(|r| r.get("session_id"))
            .is_some()
    );

    let normal_still_blocked = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"rogue-direct"}}}"#,
        orch_policy,
        normal_origin,
        Some(SessionId::new(2)),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        normal_still_blocked
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    // 7. Helper PTY still respects McpPolicyTier::Off and ReadOnly fail-closed.
    let off_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"owo_mux_get_state","arguments":{}}}"#,
        McpPolicy::with_tier(McpPolicyTier::Off, true),
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        off_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    let ro_reply = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"blocked"}}}"#,
        McpPolicy::with_tier(McpPolicyTier::ReadOnly, true),
        helper_origin,
        Some(helper_id),
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        ro_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    Ok(())
}

#[test]
fn mcp_workspace_presets_list_launch_and_save_round_trip() -> Result<(), Box<dyn std::error::Error>>
{
    use owo_mux_core::{WorkspacePreset, WorkspacePresetSession};

    let mut sim = SimControlServer::new_with_local_session()?;
    sim.set_workspace_presets(vec![
        WorkspacePreset {
            slug: "owo".into(),
            schema_version: 1,
            label: "OwO".into(),
            include: vec![],
            sessions: vec![WorkspacePresetSession {
                folder: Some("OwO".into()),
                title: "Spec".into(),
                host: "local".into(),
                cwd: Some("/tmp/owo-spec".into()),
                agent: Some("agy".into()),
            }],
        },
        WorkspacePreset {
            slug: "all".into(),
            schema_version: 1,
            label: "All Workspaces".into(),
            include: vec!["owo".into()],
            sessions: vec![WorkspacePresetSession {
                folder: Some("WSD".into()),
                title: "wsd".into(),
                host: "local".into(),
                cwd: None,
                agent: None,
            }],
        },
    ]);
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let listed = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"owo_mux_list_presets","arguments":{}}}"#,
    )?;
    let listed_payload = extract_tool_payload(&listed)?;
    let presets = listed_payload
        .get("presets")
        .and_then(JsonValue::as_array)
        .ok_or("missing presets array")?;
    assert_eq!(presets.len(), 2);

    // First launch creates 2 folders (OwO, WSD) and 2 sessions (Spec, wsd).
    let launch_1 = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"owo_mux_launch_preset","arguments":{"slug":"all"}}}"#,
    )?;
    let launch_1_payload = extract_tool_payload(&launch_1)?;
    assert_eq!(
        launch_1_payload
            .get("created_folders")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );
    assert_eq!(
        launch_1_payload
            .get("created_sessions")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );
    assert_eq!(
        launch_1_payload
            .get("skipped_sessions")
            .and_then(JsonValue::as_i64),
        Some(0)
    );

    // Re-launching is idempotent: 0 created, 2 skipped.
    let launch_2 = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"owo_mux_launch_preset","arguments":{"slug":"all"}}}"#,
    )?;
    let launch_2_payload = extract_tool_payload(&launch_2)?;
    assert_eq!(
        launch_2_payload
            .get("created_folders")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(0)
    );
    assert_eq!(
        launch_2_payload
            .get("created_sessions")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(0)
    );
    assert_eq!(
        launch_2_payload
            .get("skipped_sessions")
            .and_then(JsonValue::as_i64),
        Some(2)
    );

    // Save current layout into a new preset slug.
    let saved = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"owo_mux_save_preset","arguments":{"slug":"snap","label":"Snapshot"}}}"#,
    )?;
    let saved_payload = extract_tool_payload(&saved)?;
    assert_eq!(
        saved_payload
            .get("preset")
            .and_then(|p| p.get("slug"))
            .and_then(JsonValue::as_str),
        Some("snap")
    );
    assert_eq!(
        saved_payload
            .get("preset")
            .and_then(|p| p.get("label"))
            .and_then(JsonValue::as_str),
        Some("Snapshot")
    );
    assert_eq!(
        saved_payload
            .get("preset")
            .and_then(|p| p.get("sessions"))
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(3)
    );

    // Invalid slug is rejected with JSONRPC_INVALID_PARAMS.
    let bad_slug = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"owo_mux_launch_preset","arguments":{"slug":"../evil"}}}"#,
    )?;
    assert_eq!(
        bad_slug
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_INVALID_PARAMS)
    );

    Ok(())
}

#[test]
fn service_describe_returns_canonical_ability_manifest() -> Result<(), Box<dyn std::error::Error>> {
    let line = owo_mux_core::handle_control_socket_line(
        r#"{"jsonrpc":"2.0","id":42,"method":"service/describe","params":{}}"#,
        McpPolicy::default(),
        &mut |_cmd| Ok(JsonValue::Object(BTreeMap::new())),
    );
    let resp = parse_json(&line)?;
    let result = resp
        .get("result")
        .ok_or("missing result in service/describe response")?;
    assert_eq!(
        result.get("service_id").and_then(JsonValue::as_str),
        Some("mux")
    );
    assert_eq!(
        result.get("direct_socket_path").and_then(JsonValue::as_str),
        Some("~/Library/Application Support/owo/mux/control.sock")
    );
    assert_eq!(
        result.get("abilities"),
        Some(&owo_mux_core::build_ability_manifest_json())
    );
    Ok(())
}

#[test]
fn register_external_app_session_window_key_wire_parsing_and_ability_manifest()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = McpServer::new(McpPolicy::default(), SimControlServer::new_with_local_session()?);

    // AbilityManifest advertises `window_key` on `mux.register_external_app_session`.
    let manifest = owo_mux_core::build_ability_manifest_json();
    let register_ability = manifest
        .get("commands")
        .and_then(JsonValue::as_array)
        .and_then(|cmds| {
            cmds.iter().find(|cmd| {
                cmd.get("name").and_then(JsonValue::as_str)
                    == Some("mux.register_external_app_session")
            })
        })
        .ok_or("missing mux.register_external_app_session in ability manifest")?;
    let window_key_prop = register_ability
        .get("input_schema")
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("window_key"))
        .ok_or("missing window_key property in ability manifest schema")?;
    assert_eq!(
        window_key_prop.get("type").and_then(JsonValue::as_str),
        Some("string")
    );

    // Same PID with window_key None vs Some("consts-models:1") creates two distinct sessions.
    let main_resp = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"RuneLite","pid":7777}}}"#,
    )?)?;
    let main_id = main_resp
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing main session_id")?;

    let models_resp = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"consts-Models","pid":7777,"window_key":"consts-models:1"}}}"#,
    )?)?;
    let models_id = models_resp
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing models session_id")?;
    assert_ne!(main_id, models_id);

    // Repeating same window_key upserts in place and get_session_status exposes external_app.window_key.
    let upsert_resp = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"consts-Models v2","pid":7777,"window_key":"consts-models:1"}}}"#,
    )?)?;
    assert_eq!(
        upsert_resp.get("session_id").and_then(JsonValue::as_u64),
        Some(models_id)
    );

    let status_resp = extract_tool_payload(&call_mcp(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"get_session_status","arguments":{{"session_id":{models_id}}}}}}}"#
        ),
    )?)?;
    assert_eq!(
        status_resp
            .get("external_app")
            .and_then(|ext| ext.get("window_key"))
            .and_then(JsonValue::as_str),
        Some("consts-models:1")
    );

    // Invalid window_key and surface+window_key combinations are rejected with JSONRPC_INVALID_PARAMS.
    for (id, line) in [
        (
            5,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bad","pid":7777,"window_key":"bad/key"}}}"#,
        ),
        (
            6,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"register_external_app_session","arguments":{"title":"Bad","surface":"print","window_key":"k1"}}}"#,
        ),
    ] {
        let err = call_mcp(&mut server, line)?;
        assert_eq!(
            err.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_INVALID_PARAMS),
            "expected invalid params for id {id}, got {err:?}"
        );
    }

    Ok(())
}

#[test]
fn authorize_command_for_peer_allows_inside_pty_secondary_window_key_for_own_pid_ancestry()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{ExternalAppTarget, authorize_command_for_peer_with_target};

    let s1 = SessionId::new(1);
    let s2 = SessionId::new(2);
    let s_models = SessionId::new(3);
    // Process tree: pty root 1001 -> RuneLite JVM 2001 -> helper child 3001; sibling PTY 1002 -> 2002.
    let parent_of = |pid: u32| match pid {
        3001 => Some(2001),
        2001 => Some(1001),
        1001 => Some(500),
        2002 => Some(1002),
        1002 => Some(500),
        500 => Some(1),
        _ => None,
    };

    let models_target = ExternalAppTarget::new(None, Some("RuneLite".into()), Some(2001), None)?
        .with_window_key(Some("consts-models:1".into()))?;
    let no_key_target = ExternalAppTarget::new(None, Some("RuneLite".into()), Some(2001), None)?;
    let other_pty_target =
        ExternalAppTarget::new(None, Some("Other".into()), Some(2002), None)?
            .with_window_key(Some("other:1".into()))?;

    let release_models = ControlCommand::ReleaseExternalAppSession {
        session_id: s_models,
    };
    let status_models = ControlCommand::SetSessionStatus {
        session_id: s_models,
        status: SessionStatus::NeedsAttention,
        subtitle: Some("3D ready".into()),
        indicator: None,
    };

    // 1. Same-PID RuneLite peer inside PTY s1 can release and update status on its own secondary window_key session.
    let jvm_origin = ControlPeerOrigin::InsidePty {
        peer_pid: 2001,
        pty_pid: 1001,
    };
    assert!(
        authorize_command_for_peer_with_target(
            &release_models,
            jvm_origin,
            Some(s1),
            true,
            Some(&models_target),
            parent_of,
        )
        .is_ok()
    );
    assert!(
        authorize_command_for_peer_with_target(
            &status_models,
            jvm_origin,
            Some(s1),
            true,
            Some(&models_target),
            parent_of,
        )
        .is_ok()
    );

    // 2. Child helper (3001) spawned by RuneLite (2001) inside PTY s1 can also release it via ancestry.
    let child_origin = ControlPeerOrigin::InsidePty {
        peer_pid: 3001,
        pty_pid: 1001,
    };
    assert!(
        authorize_command_for_peer_with_target(
            &release_models,
            child_origin,
            Some(s1),
            true,
            Some(&models_target),
            parent_of,
        )
        .is_ok()
    );

    // 3. Sibling PTY s2 (peer_pid 2002, pty_pid 1002) is DENIED releasing s1's secondary window_key session.
    let sibling_origin = ControlPeerOrigin::InsidePty {
        peer_pid: 2002,
        pty_pid: 1002,
    };
    assert!(matches!(
        authorize_command_for_peer_with_target(
            &release_models,
            sibling_origin,
            Some(s2),
            true,
            Some(&models_target),
            parent_of,
        ),
        Err(ControlError::CapabilityDenied { .. })
    ));

    // 4. PTY s1 is DENIED releasing a cross-session target that lacks a window_key or belongs to another PID.
    assert!(matches!(
        authorize_command_for_peer_with_target(
            &release_models,
            jvm_origin,
            Some(s1),
            true,
            Some(&no_key_target),
            parent_of,
        ),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        authorize_command_for_peer_with_target(
            &release_models,
            jvm_origin,
            Some(s1),
            true,
            Some(&other_pty_target),
            parent_of,
        ),
        Err(ControlError::CapabilityDenied { .. })
    ));

    // 5. Cross-session adopt_session_id stays DENIED even if target has a matching window_key/pid.
    let adopt_other = ControlCommand::RegisterExternalAppSession {
        title: "Hijack".into(),
        bundle_id: None,
        app_name: Some("RuneLite".into()),
        pid: Some(2001),
        surface: None,
        window_key: Some("consts-models:1".into()),
        folder: None,
        adopt_session_id: Some(s2),
    };
    assert!(matches!(
        authorize_command_for_peer_with_target(
            &adopt_other,
            jvm_origin,
            Some(s1),
            true,
            Some(&models_target),
            parent_of,
        ),
        Err(ControlError::CapabilityDenied { .. })
    ));

    // 6. Unverified peers remain strictly fail-closed.
    assert!(matches!(
        authorize_command_for_peer_with_target(
            &release_models,
            ControlPeerOrigin::Unverified,
            None,
            true,
            Some(&models_target),
            parent_of,
        ),
        Err(ControlError::CapabilityDenied { .. })
    ));

    Ok(())
}

#[test]
fn create_session_launch_preset_and_dispatch_ticket_pin_explicit_titles_against_osc_and_pane_titles()
-> TestResult {
    use owo_mux_core::{WorkspacePreset, WorkspacePresetSession};
    let mut sim = SimControlServer::new_with_local_session()?;
    let mini_id = HostId::new("mini");
    sim.runtime_mut()
        .register_host(Host::remote_ssh(mini_id.clone(), "Mac mini", "mini"))?;

    // 1. CreateSession with explicit title sets user_named = true and resists OSC/pane_title overwrites.
    let explicit_resp = sim.execute(ControlCommand::CreateSession {
        host_id: None,
        title: Some("  Build Watcher  ".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: None,
        folder_id: None,
        activate: false,
    })?;
    let explicit_id = SessionId::new(
        explicit_resp
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing explicit session_id")?,
    );
    let explicit_session = sim
        .runtime()
        .controller()
        .session(explicit_id)
        .ok_or("missing explicit session")?;
    assert_eq!(explicit_session.title, "Build Watcher");
    assert!(explicit_session.user_named);

    // 2. CreateSession without title leaves user_named = false.
    let default_resp = sim.execute(ControlCommand::CreateSession {
        host_id: Some(mini_id),
        title: None,
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: None,
        folder_id: None,
        activate: false,
    })?;
    let default_id = SessionId::new(
        default_resp
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing default session_id")?,
    );
    let default_session = sim
        .runtime()
        .controller()
        .session(default_id)
        .ok_or("missing default session")?;
    assert_eq!(default_session.title, "mini session");
    assert!(!default_session.user_named);

    // 3. LaunchPreset pins user_named = true for spawned preset sessions.
    sim.set_workspace_presets(vec![WorkspacePreset {
        slug: "pinned-preset".into(),
        schema_version: 1,
        label: "Pinned".into(),
        include: vec![],
        sessions: vec![WorkspacePresetSession {
            folder: None,
            title: "Spec".into(),
            host: "local".into(),
            cwd: None,
            agent: None,
        }],
    }]);
    let launch_resp = sim.execute(ControlCommand::LaunchPreset {
        slug: "pinned-preset".into(),
    })?;
    let preset_id = SessionId::new(
        launch_resp
            .get("created_sessions")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_u64)
            .ok_or("missing preset created_session")?,
    );
    let preset_session = sim
        .runtime()
        .controller()
        .session(preset_id)
        .ok_or("missing preset session")?;
    assert_eq!(preset_session.title, "Spec");
    assert!(preset_session.user_named);

    // 4. DispatchTicket pins user_named = true.
    let ticket = sample_ticket(608, "Protect named sessions")?;
    let ticket_id = ticket.id.clone();
    sim.set_tickets(vec![ticket]);
    let dispatch_resp = sim.execute(ControlCommand::DispatchTicket {
        ticket_id,
        host_id: None,
        agent: None,
    })?;
    let dispatch_id = SessionId::new(
        dispatch_resp
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing dispatch session_id")?,
    );
    let dispatch_session = sim
        .runtime()
        .controller()
        .session(dispatch_id)
        .ok_or("missing dispatch session")?;
    assert!(dispatch_session.user_named);
    let dispatch_title = dispatch_session.title.clone();

    // Verify OSC 0/2 and tmux pane_title cannot overwrite ANY session (pinned or default).
    for (id, expected_title) in [
        (explicit_id, "Build Watcher"),
        (preset_id, "Spec"),
        (dispatch_id, dispatch_title.as_str()),
        (default_id, "mini session"),
    ] {
        sim.runtime_mut()
            .session_backend_mut()
            .push_output(id, b"\x1b]2;Agent Clobber\x07".to_vec())?;
        sim.runtime_mut()
            .session_backend_mut()
            .set_pane_title(id, Some("workstation.attlocal.net".into()))?;
        sim.runtime_mut().pump_events_detailed_at(1_000)?;
        assert_eq!(
            sim.runtime()
                .controller()
                .session(id)
                .map(|s| s.title.as_str()),
            Some(expected_title)
        );
    }

    // Blank rename is rejected and leaves the existing title intact.
    assert!(matches!(
        sim.execute(ControlCommand::RenameSession {
            session_id: explicit_id,
            title: String::new(),
        }),
        Err(ControlError::Core(CoreError::EmptySessionTitle))
    ));
    assert_eq!(
        sim.runtime()
            .controller()
            .session(explicit_id)
            .map(|s| s.title.as_str()),
        Some("Build Watcher")
    );
    Ok(())
}

#[test]
fn set_session_status_indicator_round_trips_preserves_omitted_and_rejects_unknown() -> TestResult {
    let mut sim = SimControlServer::new_with_local_session()?;
    let session_id = SessionId::new(1);

    let initial_status = sim.execute(ControlCommand::GetSessionStatus { session_id })?;
    assert_eq!(
        initial_status.get("indicator").and_then(JsonValue::as_str),
        Some("none")
    );

    let initial_list = sim.execute(ControlCommand::ListSessions {
        host_id: None,
        status: None,
    })?;
    assert_eq!(
        initial_list
            .get("sessions")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("indicator"))
            .and_then(JsonValue::as_str),
        Some("none")
    );

    let initial_state = sim.execute(ControlCommand::GetState)?;
    assert_eq!(
        initial_state
            .get("sessions")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("indicator"))
            .and_then(JsonValue::as_str),
        Some("none")
    );

    let mut server = McpServer::new(McpPolicy::default(), sim);
    let tools_json = call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
    )?;
    let set_status_tool = tools_json
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .and_then(|arr| {
            arr.iter().find(|t| {
                t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_set_session_status")
            })
        })
        .ok_or("missing owo_mux_set_session_status tool descriptor")?;
    let input_schema = set_status_tool
        .get("inputSchema")
        .ok_or("missing inputSchema")?;
    assert!(
        input_schema
            .get("properties")
            .and_then(|p| p.get("indicator"))
            .is_some(),
        "set_session_status schema must include indicator property"
    );
    let required: Vec<&str> = input_schema
        .get("required")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    assert!(!required.contains(&"indicator"));

    let set_rec_payload = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_session_status","arguments":{"session_id":1,"status":"running","indicator":"recording"}}}"#,
    )?)?;
    assert_eq!(
        set_rec_payload.get("indicator").and_then(JsonValue::as_str),
        Some("recording")
    );
    assert_eq!(
        server
            .backend()
            .runtime()
            .controller()
            .session(session_id)
            .map(|s| s.indicator),
        Some(owo_mux_core::SessionIndicator::Recording)
    );

    let omit_payload = extract_tool_payload(&call_mcp(
        &mut server,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"set_session_status","arguments":{"session_id":1,"status":"needs_attention"}}}"#,
    )?)?;
    assert_eq!(
        omit_payload.get("indicator").and_then(JsonValue::as_str),
        Some("recording")
    );
    assert_eq!(
        omit_payload.get("status").and_then(JsonValue::as_str),
        Some("needs_attention")
    );

    for (id, args) in [
        (4, r#"{"session_id":1,"status":"running","indicator":"blinking"}"#),
        (5, r#"{"session_id":1,"status":"running","indicator":123}"#),
    ] {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"set_session_status","arguments":{args}}}}}"#
        );
        let resp = call_mcp(&mut server, &line)?;
        assert!(
            resp.get("error").is_some(),
            "expected error for invalid indicator args {args}, got {resp:?}"
        );
    }
    assert_eq!(
        server
            .backend()
            .runtime()
            .controller()
            .session(session_id)
            .map(|s| s.indicator),
        Some(owo_mux_core::SessionIndicator::Recording)
    );

    let mut sim_ctl = SimControlServer::new_with_local_session()?;
    let rec_cmd = ControlCommand::SetSessionStatus {
        session_id,
        status: SessionStatus::Running,
        subtitle: None,
        indicator: Some(owo_mux_core::SessionIndicator::Recording),
    };
    let rec_encoded = encode_control_ctl_request(6, &rec_cmd);
    let rec_resp = owo_mux_core::handle_control_socket_line(
        &rec_encoded,
        McpPolicy::default(),
        |cmd| sim_ctl.execute(cmd),
    );
    let rec_payload = decode_control_socket_response(
        6,
        "set_session_status",
        CapabilityTier::Customize,
        &rec_resp,
    )?;
    assert_eq!(
        rec_payload.get("indicator").and_then(JsonValue::as_str),
        Some("recording")
    );

    let clear_cmd = ControlCommand::SetSessionStatus {
        session_id,
        status: SessionStatus::Running,
        subtitle: None,
        indicator: Some(owo_mux_core::SessionIndicator::None),
    };
    let clear_encoded = encode_control_ctl_request(7, &clear_cmd);
    let clear_resp = owo_mux_core::handle_control_socket_line(
        &clear_encoded,
        McpPolicy::default(),
        |cmd| sim_ctl.execute(cmd),
    );
    let clear_payload = decode_control_socket_response(
        7,
        "set_session_status",
        CapabilityTier::Customize,
        &clear_resp,
    )?;
    assert_eq!(
        clear_payload.get("indicator").and_then(JsonValue::as_str),
        Some("none")
    );
    assert_eq!(
        sim_ctl
            .execute(ControlCommand::GetState)?
            .get("sessions")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("indicator"))
            .and_then(JsonValue::as_str),
        Some("none")
    );

    Ok(())
}

#[test]
fn default_open_policy_manifest_ctl_parity_and_open_world_sections() -> TestResult {
    use owo_mux_core::{
        McpApprovalQueue, McpPolicyDecision, McpPolicyLoadOutcome, McpPolicyTier,
        authorize_command_for_peer_with_target, build_ability_manifest_json,
        handle_control_socket_line_with_approvals, parse_mcp_policy_toml,
    };

    let def = McpPolicy::default();
    assert_eq!(def.tier, McpPolicyTier::Allow);
    assert!(def.allow_orchestrate);
    assert!(!def.deny_pty_descendants);
    assert!(!def.verify_peer_token);
    assert!(!def.prompt_user_staging);

    let missing_default = McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Missing, None, None);
    assert_eq!(missing_default, def);
    let missing_cli_off =
        McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Missing, Some(false), None);
    assert!(!missing_cli_off.allow_orchestrate);
    let missing_cfg_off =
        McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Missing, None, Some(false));
    assert!(!missing_cfg_off.allow_orchestrate);
    let failed_closed = McpPolicy::from_policy_file(
        &McpPolicyLoadOutcome::FailedClosed {
            reason: "corrupt".into(),
        },
        Some(true),
        Some(true),
    );
    assert_eq!(failed_closed.tier, McpPolicyTier::Off);
    assert!(!failed_closed.allow_orchestrate);
    assert!(failed_closed.deny_pty_descendants);
    assert!(failed_closed.verify_peer_token);

    let open_world = parse_mcp_policy_toml(
        r#"
schema_version = 1
default_action = "allow"
[services.engine]
mode = "allow"
[services.pixel]
mode = "read-only"
[services.drop-in_01]
mode = "prompt-user"
[services.mux]
verify_peer_token = false
"#,
    )?;
    assert_eq!(open_world.mux_mode, McpPolicyTier::Allow);
    assert!(open_world.allow_orchestrate);
    assert!(!open_world.deny_pty_descendants);
    assert!(!open_world.verify_peer_token);
    let loaded_open =
        McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Loaded(open_world), None, None);
    assert!(loaded_open.allow_orchestrate);
    assert!(!loaded_open.prompt_user_staging);

    let explicit_no_orch = parse_mcp_policy_toml(
        "schema_version = 1\ndefault_action = \"allow\"\n[services.mux]\nmode = \"allow\"\nallow_orchestrate = false\n",
    )?;
    let loaded_staged = McpPolicy::from_policy_file(
        &McpPolicyLoadOutcome::Loaded(explicit_no_orch),
        None,
        None,
    );
    assert!(!loaded_staged.allow_orchestrate);
    assert!(loaded_staged.prompt_user_staging);
    assert_eq!(
        loaded_staged.evaluate_tier(CapabilityTier::Orchestrate),
        McpPolicyDecision::PromptUser
    );

    let read_only_file = parse_mcp_policy_toml(
        "schema_version = 1\ndefault_action = \"read-only\"\n[services.mux]\nmode = \"read-only\"\n",
    )?;
    assert!(!read_only_file.allow_orchestrate);
    let loaded_ro =
        McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Loaded(read_only_file), None, None);
    assert_eq!(loaded_ro.tier, McpPolicyTier::ReadOnly);
    assert_eq!(loaded_ro.evaluate_tier(CapabilityTier::Read), McpPolicyDecision::Allow);
    assert_eq!(loaded_ro.evaluate_tier(CapabilityTier::Customize), McpPolicyDecision::Deny);

    let too_long = format!("schema_version = 1\ndefault_action = \"allow\"\n[services.{}]\nmode = \"allow\"\n", "a".repeat(33));
    for bad_section in [
        "schema_version = 1\ndefault_action = \"allow\"\n[services.]\nmode = \"allow\"\n",
        "schema_version = 1\ndefault_action = \"allow\"\n[services.UPPER]\nmode = \"allow\"\n",
        "schema_version = 1\ndefault_action = \"allow\"\n[services.-leading]\nmode = \"allow\"\n",
        "schema_version = 1\ndefault_action = \"allow\"\n[services.nested.sub]\nmode = \"allow\"\n",
        "schema_version = 1\ndefault_action = \"allow\"\n[unknown]\nmode = \"allow\"\n",
        too_long.as_str(),
    ] {
        assert!(
            parse_mcp_policy_toml(bad_section).is_err(),
            "invalid section must fail closed: {bad_section}"
        );
    }

    for (name, cmd) in [
        ("list_palettes", ControlCommand::ListPalettes),
        ("list_ambients", ControlCommand::ListAmbients),
        ("list_buddy_sprites", ControlCommand::ListBuddySprites),
    ] {
        assert_eq!(tool_tier_by_name(name), Some(CapabilityTier::Read));
        assert_eq!(cmd.tier(), CapabilityTier::Read);
    }

    let manifest = build_ability_manifest_json();
    let commands = manifest
        .get("commands")
        .and_then(JsonValue::as_array)
        .ok_or("missing manifest commands")?;
    let mut privileged_count = 0usize;
    for entry in commands {
        if entry.get("risk_tier").and_then(JsonValue::as_str) == Some("privileged") {
            privileged_count += 1;
            assert_eq!(
                entry.get("requires_approval").and_then(JsonValue::as_bool),
                Some(false),
                "privileged command {:?} must emit requires_approval: false",
                entry.get("name")
            );
        }
    }
    assert!(privileged_count >= 17);

    let mut sim = SimControlServer::new_with_local_session()?;
    let approvals = std::sync::Mutex::new(McpApprovalQueue::new());
    for (id, name, args) in [
        (1, "capture_screenshot", r#"{}"#),
        (2, "set_buddy_species", r#"{"session_id":1,"species":"owl"}"#),
        (3, "set_buddy_note", r#"{"session_id":1,"note":"hi"}"#),
        (4, "request_orchestrate", r#"{}"#),
    ] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"ctl/call","params":{{"name":"{name}","arguments":{args}}}}}"#
        );
        let resp = parse_json(&handle_control_socket_line_with_approvals(
            &req,
            McpPolicy::default(),
            ControlPeerOrigin::External,
            None,
            &approvals,
            |_| {},
            || JsonValue::Null,
            |cmd| sim.execute(cmd),
        ))?;
        assert!(
            resp.get("result").is_some(),
            "ctl/call `{name}` must succeed under default-open policy, got {resp:?}"
        );
    }
    let get_apr_resp = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":5,"method":"ctl/call","params":{"name":"get_approval","arguments":{"approval_id":"apr_0000000000000000"}}}"#,
        McpPolicy::default(),
        ControlPeerOrigin::External,
        None,
        &approvals,
        |_| {},
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert_eq!(
        get_apr_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(owo_mux_core::JSONRPC_EXECUTION_ERROR),
        "ctl/call get_approval must be recognized (not UnknownTool), got {get_apr_resp:?}"
    );

    let helper_origin = ControlPeerOrigin::HelperPty {
        peer_pid: 9001,
        pty_pid: 9000,
        session_id: SessionId::new(1),
    };
    let mut staged = 0usize;
    let helper_direct = parse_json(&handle_control_socket_line_with_approvals(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"direct-helper"}}}"#,
        McpPolicy::default(),
        helper_origin,
        Some(SessionId::new(1)),
        &approvals,
        |_| staged += 1,
        || JsonValue::Null,
        |cmd| sim.execute(cmd),
    ))?;
    assert!(helper_direct.get("result").is_some());
    assert_eq!(staged, 0);

    let sibling_release = ControlCommand::ReleaseExternalAppSession {
        session_id: SessionId::new(2),
    };
    let inside = ControlPeerOrigin::InsidePty {
        peer_pid: 3001,
        pty_pid: 3000,
    };
    assert!(
        authorize_command_for_peer_with_target(
            &sibling_release,
            inside,
            Some(SessionId::new(1)),
            false,
            None,
            |_| None,
        )
        .is_ok()
    );
    assert!(
        authorize_command_for_peer_with_target(
            &sibling_release,
            inside,
            Some(SessionId::new(1)),
            true,
            None,
            |_| None,
        )
        .is_err()
    );

    Ok(())
}

#[test]
fn owo_ctl_semver_2_0_0_advertised_in_health_manifest_and_service_describe() -> TestResult {
    use owo_mux_core::{
        OWO_CTL_MIN_PROTOCOL_SEMVER, OWO_CTL_PROTOCOL_SEMVER, build_ability_manifest_json,
        build_service_describe_result,
    };

    assert_eq!(OWO_CTL_PROTOCOL_SEMVER, "2.0.0");
    assert_eq!(OWO_CTL_MIN_PROTOCOL_SEMVER, "2.0.0");

    let manifest = build_ability_manifest_json();
    assert_eq!(
        manifest.get("ctl_protocol_version").and_then(JsonValue::as_str),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );

    let describe = build_service_describe_result("0.1.0", 4242, "~/Library/Application Support/owo/mux/control.sock");
    assert_eq!(
        describe.get("ctl_protocol_version").and_then(JsonValue::as_str),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );
    assert_eq!(
        describe
            .get("abilities")
            .and_then(|v| v.get("ctl_protocol_version"))
            .and_then(JsonValue::as_str),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );

    let detail_report = HealthReport::with_detail(
        HealthStatus::NotRunning,
        "/tmp/mux.sock".into(),
        "offline".into(),
    );
    assert_eq!(
        detail_report.ctl_protocol_version.as_deref(),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );
    let round_tripped = HealthReport::from_json(&detail_report.to_json())?;
    assert_eq!(round_tripped, detail_report);

    let heartbeat = UiHeartbeat::new(Some(10_000), DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS);
    let snap = heartbeat.snapshot_at(10_050, 777, std::path::Path::new("/tmp/mux.sock"), true);
    assert_eq!(
        snap.ctl_protocol_version.as_deref(),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );
    let snap_json = snap.to_json();
    assert_eq!(
        snap_json.get("ctl_protocol_version").and_then(JsonValue::as_str),
        Some(OWO_CTL_PROTOCOL_SEMVER)
    );
    assert_eq!(HealthReport::from_json(&snap_json)?, snap);

    let legacy_without_ctl = parse_json(
        r#"{"status":"ok","socket_path":"/tmp/mux.sock","version":"0.1.0","unknown_extra":123}"#,
    )?;
    let parsed_legacy = HealthReport::from_json(&legacy_without_ctl)?;
    assert_eq!(parsed_legacy.ctl_protocol_version, None);

    for bad_payload in [
        r#"{"status":"ok","socket_path":"/tmp/mux.sock","version":"0.1.0","ctl_protocol_version":2}"#,
        r#"{"status":"ok","socket_path":"/tmp/mux.sock","version":"0.1.0","ctl_protocol_version":true}"#,
        r#"{"status":"ok","socket_path":"/tmp/mux.sock","version":"0.1.0","ctl_protocol_version":[]}"#,
        r#"{"status":"ok","socket_path":"/tmp/mux.sock","version":"0.1.0","ctl_protocol_version":{}}"#,
    ] {
        let parsed = parse_json(bad_payload)?;
        assert!(
            HealthReport::from_json(&parsed).is_err(),
            "non-string ctl_protocol_version must fail cleanly: {bad_payload}"
        );
    }

    Ok(())
}

#[test]
fn mcp_action_parity_tool_catalog_and_ability_manifest_match_exact_counts()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        AmbientPreset, DrawerSectionTarget, SampleArtifactKind, SpeakTabTarget,
        TerminalOutputFormat, TerminalRoleTarget, build_ability_manifest_json,
    };

    let mut default_mcp = McpServer::new(
        McpPolicy::with_orchestrate(false),
        SimControlServer::new_with_local_session()?,
    );
    let default_tools_resp = parse_json(
        &default_mcp
            .handle_json_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
            .ok_or("missing default tools/list response")?,
    )?;
    let default_tools = default_tools_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing default tools array")?;

    let mut full_mcp = McpServer::new(
        McpPolicy::with_orchestrate(true),
        SimControlServer::new_with_local_session()?,
    );
    let full_tools_resp = parse_json(
        &full_mcp
            .handle_json_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
            .ok_or("missing full tools/list response")?,
    )?;
    let full_tools = full_tools_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing full tools array")?;

    let manifest = build_ability_manifest_json();
    let manifest_cmds = manifest
        .get("commands")
        .and_then(JsonValue::as_array)
        .ok_or("missing manifest commands")?;

    assert_eq!(default_tools.len(), 94);
    assert_eq!(full_tools.len(), 129);
    assert_eq!(manifest_cmds.len(), 133);

    assert_eq!(tool_tier_by_name("set_keep_alive_popover"), None);
    assert!(!full_tools.iter().any(|t| {
        t.get("name").and_then(JsonValue::as_str) == Some("owo_mux_set_keep_alive_popover")
    }));
    assert!(!manifest_cmds.iter().any(|c| {
        c.get("name").and_then(JsonValue::as_str) == Some("mux.set_keep_alive_popover")
    }));

    let parity_commands = vec![
        ControlCommand::CreateFolder {
            name: Some("Sprint".into()),
            session_id: Some(SessionId::new(1)),
        },
        ControlCommand::RenameFolder {
            folder_id: "folder-1".into(),
            name: "Renamed".into(),
        },
        ControlCommand::SetFolderCollapsed {
            folder_id: "folder-1".into(),
            collapsed: true,
        },
        ControlCommand::MoveSessionToFolder {
            session_id: SessionId::new(1),
            folder_id: Some("folder-1".into()),
        },
        ControlCommand::MoveSessionToFolder {
            session_id: SessionId::new(1),
            folder_id: None,
        },
        ControlCommand::UngroupFolder {
            folder_id: "folder-1".into(),
        },
        ControlCommand::CloseFolder {
            folder_id: "folder-1".into(),
        },
        ControlCommand::ReorderSidebarItems {
            session_ids: Some(vec![SessionId::new(2), SessionId::new(1)]),
            folder_ids: Some(vec!["folder-2".into(), "folder-1".into()]),
        },
        ControlCommand::ListAgentProfiles,
        ControlCommand::CreateSession {
            host_id: Some(HostId::new("local")),
            title: Some("Agent Run".into()),
            working_directory: Some("/tmp".into()),
            program: None,
            args: Vec::new(),
            agent_profile: Some("claude".into()),
            folder_id: Some("folder-1".into()),
            activate: false,
        },
        ControlCommand::ListUnattachedTmuxPanes,
        ControlCommand::AttachTmuxPane {
            host_id: HostId::new("devbox"),
            tmux_pane_id: "%3".into(),
        },
        ControlCommand::ListSessionHistory,
        ControlCommand::ReopenClosedSession {
            index: Some(0),
            tmux_pane_id: None,
            title: None,
        },
        ControlCommand::DeleteSessionHistoryEntry {
            index: None,
            tmux_pane_id: Some("%5".into()),
            title: None,
        },
        ControlCommand::ClearSessionHistory,
        ControlCommand::ClearAllSessions,
        ControlCommand::DeletePreset {
            slug: "dev-layout".into(),
        },
        ControlCommand::ReadTerminal {
            session_id: Some(SessionId::new(1)),
            scrollback_lines: Some(120),
            offset: Some(10),
            format: TerminalOutputFormat::Markdown,
            copy_to_clipboard: true,
        },
        ControlCommand::RefreshAll,
        ControlCommand::RefreshTickets,
        ControlCommand::RefreshArtifacts,
        ControlCommand::RefreshSystemMonitor,
        ControlCommand::ClearScrollback {
            role: TerminalRoleTarget::Helper,
        },
        ControlCommand::CopyTerminalScreen {
            session_id: Some(SessionId::new(1)),
            role: TerminalRoleTarget::Center,
            format: TerminalOutputFormat::Markdown,
        },
        ControlCommand::ShareArtifactGist {
            path: Some("/tmp/demo.html".into()),
            title: Some("Demo".into()),
        },
        ControlCommand::OpenArtifactInBrowser {
            path: Some("/tmp/demo.html".into()),
        },
        ControlCommand::ShowTerminalKeepTabs,
        ControlCommand::OpenSampleArtifact {
            kind: SampleArtifactKind::Html,
        },
        ControlCommand::EnsureHelperSession,
        ControlCommand::RestartHelperSession,
        ControlCommand::LaunchSpeak,
        ControlCommand::RefreshSpeakTranscripts,
        ControlCommand::SelectSpeakTab {
            tab: SpeakTabTarget::Meetings,
        },
        ControlCommand::OpenSpeakTranscript {
            id: "tr-123".into(),
        },
        ControlCommand::CloseSpeakTranscript,
        ControlCommand::InsertSpeakTranscript {
            text: Some("hello world".into()),
            id: None,
        },
        ControlCommand::SelectSystemMonitorHost {
            host_id: HostId::new("local"),
        },
        ControlCommand::NudgeDailyAudit,
        ControlCommand::RequestLidSleepApproval,
        ControlCommand::ListLocalBuddyPacks,
        ControlCommand::PreviewAmbient {
            preset: Some(AmbientPreset::HarmonicRibbons),
            custom_ambient_id: None,
        },
        ControlCommand::ClearAmbientPreview,
        ControlCommand::NextAmbientPreset,
        ControlCommand::CyclePanelLayout,
        ControlCommand::ToggleDrawerSection {
            drawer: DrawerSectionTarget::Artifacts,
            session_id: SessionId::new(1),
        },
        ControlCommand::DismissTicketDispatchNotice,
    ];

    for cmd in parity_commands {
        let name = cmd.tool_name();
        assert_eq!(tool_tier_by_name(name), Some(cmd.tier()));
        let expected_mcp = format!("owo_mux_{name}");
        assert!(
            full_tools
                .iter()
                .any(|t| t.get("name").and_then(JsonValue::as_str) == Some(expected_mcp.as_str())),
            "missing {expected_mcp} from tools/list"
        );
        let expected_manifest = format!("mux.{name}");
        assert!(
            manifest_cmds.iter().any(|c| {
                c.get("name").and_then(JsonValue::as_str) == Some(expected_manifest.as_str())
            }),
            "missing {expected_manifest} from AbilityManifest"
        );
        let roundtripped = ControlCommand::from_tool_call(name, &cmd.to_wire_params())?;
        assert_eq!(roundtripped, cmd);
    }

    Ok(())
}

#[test]
fn folder_lifecycle_and_state_serialization_parity() -> Result<(), Box<dyn std::error::Error>> {
    let mut sim = SimControlServer::new_with_local_session()?;
    let s1 = SessionId::new(1);
    let s2_res = sim.execute(ControlCommand::CreateSession {
        host_id: None,
        title: Some("Worker".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: None,
        folder_id: None,
        activate: false,
    })?;
    let s2 = SessionId::new(
        s2_res
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing s2 session_id")?,
    );

    let created_f1 = sim.execute(ControlCommand::CreateFolder {
        name: Some("Alpha".into()),
        session_id: Some(s1),
    })?;
    let f1_id = created_f1
        .get("folder")
        .and_then(|f| f.get("id"))
        .and_then(JsonValue::as_str)
        .ok_or("missing f1 id")?
        .to_string();

    let created_f2 = sim.execute(ControlCommand::CreateFolder {
        name: Some("Beta".into()),
        session_id: None,
    })?;
    let f2_id = created_f2
        .get("folder")
        .and_then(|f| f.get("id"))
        .and_then(JsonValue::as_str)
        .ok_or("missing f2 id")?
        .to_string();

    let state = sim.execute(ControlCommand::GetState)?;
    let folders = state
        .get("folders")
        .and_then(JsonValue::as_array)
        .ok_or("get_state missing folders")?;
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[0].get("name").and_then(JsonValue::as_str), Some("Alpha"));
    assert_eq!(folders[0].get("order").and_then(JsonValue::as_u64), Some(0));
    assert_eq!(folders[1].get("order").and_then(JsonValue::as_u64), Some(1));

    let list_res = sim.execute(ControlCommand::ListSessions {
        host_id: None,
        status: None,
    })?;
    let sessions = list_res
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or("list_sessions missing sessions")?;
    let s1_json = sessions
        .iter()
        .find(|s| s.get("session_id").and_then(JsonValue::as_u64) == Some(s1.raw()))
        .ok_or("missing s1")?;
    assert_eq!(
        s1_json.get("folder_id").and_then(JsonValue::as_str),
        Some(f1_id.as_str())
    );

    let renamed = sim.execute(ControlCommand::RenameFolder {
        folder_id: f1_id.clone(),
        name: "Alpha Prime".into(),
    })?;
    assert_eq!(
        renamed
            .get("folder")
            .and_then(|f| f.get("name"))
            .and_then(JsonValue::as_str),
        Some("Alpha Prime")
    );

    let collapsed = sim.execute(ControlCommand::SetFolderCollapsed {
        folder_id: f1_id.clone(),
        collapsed: true,
    })?;
    assert_eq!(
        collapsed
            .get("folder")
            .and_then(|f| f.get("collapsed"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let moved = sim.execute(ControlCommand::MoveSessionToFolder {
        session_id: s2,
        folder_id: Some(f2_id.clone()),
    })?;
    assert_eq!(
        moved.get("folder_id").and_then(JsonValue::as_str),
        Some(f2_id.as_str())
    );

    let reordered = sim.execute(ControlCommand::ReorderSidebarItems {
        session_ids: Some(vec![s2, s1]),
        folder_ids: Some(vec![f2_id.clone(), f1_id.clone()]),
    })?;
    let ordered_folders = reordered
        .get("folder_ids")
        .and_then(JsonValue::as_array)
        .ok_or("missing folder_ids")?;
    assert_eq!(ordered_folders[0].as_str(), Some(f2_id.as_str()));

    let ungrouped = sim.execute(ControlCommand::UngroupFolder {
        folder_id: f2_id.clone(),
    })?;
    assert_eq!(
        ungrouped.get("ungrouped").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(sim.runtime().controller().session(s2).is_some());

    let closed = sim.execute(ControlCommand::CloseFolder {
        folder_id: f1_id.clone(),
    })?;
    let closed_ids = closed
        .get("closed_session_ids")
        .and_then(JsonValue::as_array)
        .ok_or("missing closed_session_ids")?;
    assert_eq!(closed_ids.len(), 1);
    assert!(sim.runtime().controller().session(s1).is_none());
    assert!(sim.runtime().controller().folder(&f1_id).is_none());

    Ok(())
}

#[test]
fn create_session_agent_profile_folder_presets_and_scrollback_read()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::TerminalOutputFormat;

    let mut sim = SimControlServer::new_with_local_session()?;
    let profiles_res = sim.execute(ControlCommand::ListAgentProfiles)?;
    let profiles = profiles_res
        .get("profiles")
        .and_then(JsonValue::as_array)
        .ok_or("missing profiles array")?;
    assert!(profiles.iter().any(|p| p.get("id").and_then(JsonValue::as_str) == Some("claude")));

    let folder_res = sim.execute(ControlCommand::CreateFolder {
        name: Some("Agents".into()),
        session_id: None,
    })?;
    let folder_id = folder_res
        .get("folder")
        .and_then(|f| f.get("id"))
        .and_then(JsonValue::as_str)
        .ok_or("missing folder id")?
        .to_string();

    let created = sim.execute(ControlCommand::CreateSession {
        host_id: None,
        title: Some("Claude Agent".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        agent_profile: Some("claude".into()),
        folder_id: Some(folder_id.clone()),
        activate: false,
    })?;
    assert_eq!(
        created.get("agent_profile").and_then(JsonValue::as_str),
        Some("claude")
    );
    assert_eq!(
        created.get("folder_id").and_then(JsonValue::as_str),
        Some(folder_id.as_str())
    );
    let sid = SessionId::new(
        created
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing session_id")?,
    );

    sim.execute(ControlCommand::SavePreset {
        slug: "test-preset".into(),
        label: Some("Test Preset".into()),
    })?;
    let deleted = sim.execute(ControlCommand::DeletePreset {
        slug: "test-preset".into(),
    })?;
    assert_eq!(deleted.get("deleted").and_then(JsonValue::as_bool), Some(true));

    sim.runtime_mut()
        .session_backend_mut()
        .push_output(sid, b"line-1\r\nline-2\r\nline-3\r\nline-4\r\n".to_vec())?;
    sim.runtime_mut().pump_events_at(500)?;
    let scrollback_read = sim.execute(ControlCommand::ReadTerminal {
        session_id: Some(sid),
        scrollback_lines: Some(2),
        offset: Some(1),
        format: TerminalOutputFormat::Markdown,
        copy_to_clipboard: true,
    })?;
    assert_eq!(
        scrollback_read.get("format").and_then(JsonValue::as_str),
        Some("markdown")
    );
    assert_eq!(
        scrollback_read.get("copied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scrollback_read
            .get("returned_lines")
            .and_then(JsonValue::as_u64),
        Some(2)
    );

    let cleared = sim.execute(ControlCommand::ClearAllSessions)?;
    assert_eq!(
        cleared
            .get("remaining_sessions")
            .and_then(JsonValue::as_u64),
        Some(0)
    );

    Ok(())
}

#[test]
fn fuzz_new_parity_tools_invalid_inputs_return_structured_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let mut sim = SimControlServer::new_with_local_session()?;

    let invalid_parse_cases: &[(&str, &str)] = &[
        ("read_terminal", r#"{"scrollback_lines": 0}"#),
        ("read_terminal", r#"{"scrollback_lines": -5}"#),
        ("read_terminal", r#"{"scrollback_lines": 99999}"#),
        ("read_terminal", r#"{"offset": -1}"#),
        ("read_terminal", r#"{"offset": 999999}"#),
        ("read_terminal", r#"{"format": "html"}"#),
        ("reorder_sidebar_items", r#"{}"#),
        ("reorder_sidebar_items", r#"{"session_ids": []}"#),
        ("reorder_sidebar_items", r#"{"session_ids": [1, 1]}"#),
        ("reorder_sidebar_items", r#"{"folder_ids": ["f1", "f1"]}"#),
        ("reopen_closed_session", r#"{}"#),
        ("delete_session_history_entry", r#"{}"#),
        ("delete_preset", r#"{"slug": "../escape"}"#),
        ("clear_scrollback", r#"{"role": "unknown"}"#),
        ("open_sample_artifact", r#"{"kind": "pdf"}"#),
        ("select_speak_tab", r#"{"tab": "bogus"}"#),
        ("preview_ambient", r#"{}"#),
        (
            "preview_ambient",
            r#"{"preset": "aurora_drift", "custom_ambient_id": "my-ambient"}"#,
        ),
        (
            "create_session",
            r#"{"agent_profile": "claude", "program": "/bin/zsh"}"#,
        ),
        (
            "create_session",
            r#"{"agent_profile": "claude", "args": ["--help"]}"#,
        ),
        (
            "toggle_drawer_section",
            r#"{"drawer": "unknown", "session_id": 1}"#,
        ),
        ("set_keep_alive_popover", r#"{"action": "close"}"#),
    ];

    for (tool, raw_args) in invalid_parse_cases {
        let parsed_args = parse_json(raw_args)?;
        assert!(
            ControlCommand::from_tool_call(tool, &parsed_args).is_err(),
            "expected parse error for {tool} with {raw_args}"
        );
    }

    assert!(sim
        .execute(ControlCommand::PreviewAmbient {
            preset: None,
            custom_ambient_id: Some("missing-ambient".into()),
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::CopyTerminalScreen {
            session_id: None,
            role: owo_mux_core::TerminalRoleTarget::Helper,
            format: owo_mux_core::TerminalOutputFormat::Plain,
        })
        .is_err());

    assert!(sim
        .execute(ControlCommand::CreateSession {
            host_id: None,
            title: None,
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: Some("nonexistent_agent_xyz".into()),
            folder_id: None,
            activate: false,
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::CreateSession {
            host_id: None,
            title: None,
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: Some("folder-missing".into()),
            activate: false,
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::RenameFolder {
            folder_id: "folder-missing".into(),
            name: "Nope".into(),
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::CloseFolder {
            folder_id: "folder-missing".into(),
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::AttachTmuxPane {
            host_id: HostId::new("local"),
            tmux_pane_id: "%9999".into(),
        })
        .is_err());
    assert!(sim
        .execute(ControlCommand::ReopenClosedSession {
            index: Some(99),
            tmux_pane_id: None,
            title: None,
        })
        .is_err());

    Ok(())
}

#[test]
fn pty_agent_default_open_mcp_rename_buddy_species_packs_and_folders_parity() -> TestResult {
    use owo_mux_core::{
        CustomBuddyFrameInput, CustomBuddyState, LocalBuddyPackAsset, LocalBuddyPackCharacterAsset,
        handle_control_socket_line_with_health_and_origin,
    };

    let mut backend = SimControlServer::new_with_local_session()?;
    let strip_16x64 = {
        let mut bytes = vec![0u8; 24];
        bytes[0..8].copy_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
        bytes[16..20].copy_from_slice(&16u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&64u32.to_be_bytes());
        bytes
    };
    let mut states = BTreeMap::new();
    states.insert(
        CustomBuddyState::Idle,
        vec![CustomBuddyFrameInput::Rgba {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        }],
    );
    let _ = backend.assets_mut().stage_buddy_sprite(
        "pixel-fox",
        Some("Pixel Fox".into()),
        None,
        states,
    )?;
    let mut packs = BTreeMap::new();
    packs.insert(
        "retro-pack".into(),
        LocalBuddyPackAsset {
            id: "retro-pack".into(),
            label: "Retro Pack".into(),
            description: None,
            hidden: false,
            characters: vec![LocalBuddyPackCharacterAsset {
                id: "demo-pal".into(),
                label: "Demo Pal".into(),
                strip_png_rel_path: "demo-pal.png".into(),
                strip_png_bytes: strip_16x64,
                frame_width: 16,
                frame_height: 16,
                frames_per_pose: 1,
                chroma_key_rgb: None,
                chroma_key_tolerance: 0,
            }],
        },
    );
    backend.assets_mut().replace_packs(packs);

    let inside_pty = ControlPeerOrigin::InsidePty {
        peer_pid: 4242,
        pty_pid: 2000,
    };

    let mut call_as_pty = |id: i64, name: &str, args: JsonValue| -> Result<JsonValue, String> {
        let mut params = BTreeMap::new();
        params.insert("name".into(), JsonValue::String(name.into()));
        params.insert("arguments".into(), args);
        let mut req = BTreeMap::new();
        req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
        req.insert("id".into(), JsonValue::Integer(id));
        req.insert("method".into(), JsonValue::String("ctl/call".into()));
        req.insert("params".into(), JsonValue::Object(params));
        let line = JsonValue::Object(req).to_json_string();
        let raw_resp = handle_control_socket_line_with_health_and_origin(
            &line,
            McpPolicy::default(),
            inside_pty,
            || JsonValue::Null,
            |cmd| backend.execute(cmd),
        );
        let parsed = owo_mux_core::parse_json(&raw_resp).map_err(|e| e.to_string())?;
        if let Some(err) = parsed.get("error") {
            return Err(format!("{name} failed: {}", err.to_json_string()));
        }
        parsed
            .get("result")
            .cloned()
            .ok_or_else(|| format!("missing result for {name}: {raw_resp}"))
    };

    // 1. rename_session succeeds for PTY agent and survives subsequent OSC/pane_title/CWD updates.
    let mut rename_args = BTreeMap::new();
    rename_args.insert("session_id".into(), JsonValue::Integer(1));
    rename_args.insert("title".into(), JsonValue::String("Agent Named".into()));
    let renamed = call_as_pty(1, "owo_mux_rename_session", JsonValue::Object(rename_args))?;
    assert_eq!(renamed.get("title").and_then(JsonValue::as_str), Some("Agent Named"));

    // 2. list_local_buddy_packs exposes composite `pack:<pack-id>:<char-id>` characters.
    let packs_payload = call_as_pty(
        2,
        "owo_mux_list_local_buddy_packs",
        JsonValue::Object(BTreeMap::new()),
    )?;
    let pack_chars = packs_payload
        .get("packs")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|p| p.get("characters"))
        .and_then(JsonValue::as_array)
        .ok_or("missing pack characters")?;
    assert_eq!(
        pack_chars[0].get("id").and_then(JsonValue::as_str),
        Some("pack:retro-pack:demo-pal")
    );

    // 3. set_buddy_species works for built-in, cross-pack icon, standalone custom, AND local pack!
    for (req_id, species_val, expected_mode) in [
        (3, "owl", Some("species")),
        (4, "agent:claude_code", Some("icon")),
        (5, "custom:pixel-fox", Some("custom_buddy")),
        (6, "pack:retro-pack:demo-pal", Some("custom_buddy")),
    ] {
        let mut args = BTreeMap::new();
        args.insert("session_id".into(), JsonValue::Integer(1));
        args.insert("species".into(), JsonValue::String(species_val.into()));
        let resp = call_as_pty(req_id, "owo_mux_set_buddy_species", JsonValue::Object(args))?;
        assert_eq!(resp.get("mode").and_then(JsonValue::as_str), expected_mode);
    }

    // 4. set_buddy_sprite accepts local pack character via both `custom_buddy_id` and `icon`.
    for (req_id, key) in [(7, "custom_buddy_id"), (8, "icon")] {
        let mut args = BTreeMap::new();
        args.insert("session_id".into(), JsonValue::Integer(1));
        args.insert(key.into(), JsonValue::String("pack:retro-pack:demo-pal".into()));
        let resp = call_as_pty(req_id, "owo_mux_set_buddy_sprite", JsonValue::Object(args))?;
        assert_eq!(
            resp.get("custom_buddy_id").and_then(JsonValue::as_str),
            Some("pack:retro-pack:demo-pal")
        );
    }

    // 5. set_buddy_note works for PTY agent.
    let mut note_args = BTreeMap::new();
    note_args.insert("session_id".into(), JsonValue::Integer(1));
    note_args.insert("note".into(), JsonValue::String("verifying #662".into()));
    let note_resp = call_as_pty(9, "owo_mux_set_buddy_note", JsonValue::Object(note_args))?;
    assert_eq!(
        note_resp.get("note").and_then(JsonValue::as_str),
        Some("verifying #662")
    );

    // 6. Folder CRUD + reorder works for PTY agent.
    let mut create_folder_args = BTreeMap::new();
    create_folder_args.insert("name".into(), JsonValue::String("Backend".into()));
    let folder = call_as_pty(
        10,
        "owo_mux_create_folder",
        JsonValue::Object(create_folder_args),
    )?;
    let folder_id = folder
        .get("folder")
        .and_then(|f| f.get("id"))
        .and_then(JsonValue::as_str)
        .ok_or("missing created folder id")?
        .to_string();

    let mut rename_folder_args = BTreeMap::new();
    rename_folder_args.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
    rename_folder_args.insert("name".into(), JsonValue::String("Services".into()));
    let _ = call_as_pty(
        11,
        "owo_mux_rename_folder",
        JsonValue::Object(rename_folder_args),
    )?;

    let mut move_args = BTreeMap::new();
    move_args.insert("session_id".into(), JsonValue::Integer(1));
    move_args.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
    let _ = call_as_pty(
        12,
        "owo_mux_move_session_to_folder",
        JsonValue::Object(move_args),
    )?;

    let mut collapse_args = BTreeMap::new();
    collapse_args.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
    collapse_args.insert("collapsed".into(), JsonValue::Bool(true));
    let _ = call_as_pty(
        13,
        "owo_mux_set_folder_collapsed",
        JsonValue::Object(collapse_args),
    )?;

    let mut ungroup_args = BTreeMap::new();
    ungroup_args.insert("folder_id".into(), JsonValue::String(folder_id));
    let _ = call_as_pty(
        14,
        "owo_mux_ungroup_folder",
        JsonValue::Object(ungroup_args),
    )?;

    Ok(())
}

#[test]
fn get_recent_logs_rpc_returns_log_path_error_count_and_lines()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = McpServer::new(
        McpPolicy::default(),
        SimControlServer::new_with_local_session()?,
    );
    assert_eq!(
        tool_tier_by_name("get_recent_logs"),
        Some(CapabilityTier::Read)
    );
    let parsed = ControlCommand::from_tool_call(
        "get_recent_logs",
        &json_args(&[
            ("limit", JsonValue::Integer(10)),
            ("level", JsonValue::String("error".into())),
        ]),
    )?;
    assert_eq!(
        parsed,
        ControlCommand::GetRecentLogs {
            limit: Some(10),
            level: Some(owo_mux_core::LogLevel::Error),
        }
    );
    assert_eq!(
        parsed.to_wire_params().get("limit"),
        Some(&JsonValue::Integer(10))
    );
    assert_eq!(
        parsed.to_wire_params().get("level"),
        Some(&JsonValue::String("error".into()))
    );

    assert!(
        ControlCommand::from_tool_call(
            "get_recent_logs",
            &json_args(&[("limit", JsonValue::Integer(0))]),
        )
        .is_err()
    );
    assert!(
        ControlCommand::from_tool_call(
            "get_recent_logs",
            &json_args(&[("level", JsonValue::String("verbose".into()))]),
        )
        .is_err()
    );

    let payload = extract_tool_payload(&call_tool(
        &mut server,
        77,
        "get_recent_logs",
        json_args(&[("limit", JsonValue::Integer(5))]),
    )?)?;
    assert!(payload.get("log_path").and_then(JsonValue::as_str).is_some());
    assert!(
        payload
            .get("error_count")
            .and_then(JsonValue::as_i64)
            .is_some()
    );
    assert!(payload.get("lines").and_then(JsonValue::as_array).is_some());
    Ok(())
}

#[test]
fn lifecycle_capability_and_close_ui_surface_and_quit_parity() -> TestResult {
    assert!(
        owo_mux_core::MUX_ABILITY_CAPABILITIES.contains(&"lifecycle"),
        "MUX_ABILITY_CAPABILITIES must advertise lifecycle per LIFE-01"
    );
    let described = owo_mux_core::build_service_describe_result("0.2.0", 42, "/tmp/mux.sock");
    let caps: Vec<&str> = described
        .get("capabilities")
        .and_then(JsonValue::as_array)
        .ok_or("missing capabilities")?
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert!(caps.contains(&"lifecycle"));

    let by_surface = ControlCommand::from_tool_call(
        "close_ui_surface",
        &json_args(&[("surface", JsonValue::String("speak".into()))]),
    )?;
    assert_eq!(
        by_surface,
        ControlCommand::CloseUiSurface {
            surface: Some("speak".into()),
            all: false,
        }
    );
    assert_eq!(
        ControlCommand::from_tool_call("close_ui_surface", &by_surface.to_wire_params())?,
        by_surface
    );

    let close_all = ControlCommand::from_tool_call(
        "close_ui_surface",
        &json_args(&[("all", JsonValue::Bool(true))]),
    )?;
    assert_eq!(
        close_all,
        ControlCommand::CloseUiSurface {
            surface: None,
            all: true,
        }
    );
    assert_eq!(
        ControlCommand::from_tool_call("close_ui_surface", &close_all.to_wire_params())?,
        close_all
    );

    for invalid in [
        JsonValue::Object(BTreeMap::new()),
        json_args(&[("all", JsonValue::Bool(false))]),
        json_args(&[
            ("surface", JsonValue::String("speak".into())),
            ("all", JsonValue::Bool(true)),
        ]),
        json_args(&[("surface", JsonValue::String("Speak/Bad".into()))]),
        json_args(&[("unknown", JsonValue::Bool(true))]),
    ] {
        assert!(
            ControlCommand::from_tool_call("close_ui_surface", &invalid).is_err(),
            "expected close_ui_surface to reject invalid args: {invalid:?}"
        );
    }

    let sim = SimControlServer::new_with_local_session()?;
    let mut server = McpServer::new(McpPolicy::with_orchestrate(true), sim);

    let _ = call_tool(
        &mut server,
        1,
        "open_ui_surface",
        json_args(&[("surface", JsonValue::String("speak".into()))]),
    )?;
    let _ = call_tool(
        &mut server,
        2,
        "open_ui_surface",
        json_args(&[("surface", JsonValue::String("mux".into()))]),
    )?;

    let closed_speak = extract_tool_payload(&call_tool(
        &mut server,
        3,
        "close_ui_surface",
        json_args(&[("surface", JsonValue::String("speak".into()))]),
    )?)?;
    assert_eq!(
        closed_speak.get("closed_count").and_then(JsonValue::as_i64),
        Some(1)
    );
    assert_eq!(
        closed_speak.get("hidden").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(!server.backend().quit_requested());

    let closed_all = extract_tool_payload(&call_tool(
        &mut server,
        4,
        "close_ui_surface",
        json_args(&[("all", JsonValue::Bool(true))]),
    )?)?;
    assert_eq!(
        closed_all.get("closed_count").and_then(JsonValue::as_i64),
        Some(2)
    );
    assert_eq!(
        closed_all.get("hidden").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(!server.backend().quit_requested());

    let quit_payload = extract_tool_payload(&call_tool(
        &mut server,
        5,
        "quit",
        JsonValue::Object(BTreeMap::new()),
    )?)?;
    assert_eq!(
        quit_payload.get("quitting").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        quit_payload.get("accepted").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        quit_payload.get("exiting").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(server.backend().quit_requested());
    Ok(())
}

#[test]
fn browser_tools_tiers_validation_and_sim_round_trip() -> TestResult {
    assert_eq!(
        tool_tier_by_name("browser.dom_snapshot"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("browser_console_logs"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("owo_mux_browser.network_log"),
        Some(CapabilityTier::Read)
    );
    assert_eq!(
        tool_tier_by_name("browser.navigate"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("browser.reload"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("browser.back"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("browser.forward"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("browser.click"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.type"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.key"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.scroll"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.screenshot"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.eval_js"),
        Some(CapabilityTier::Orchestrate)
    );

    for bad_url in [
        "",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<script>alert(1)</script>",
        "/tmp/../etc/passwd",
        "http://",
        "http://localhost/foo\nbar",
    ] {
        assert!(
            ControlCommand::from_tool_call(
                "browser.navigate",
                &json_args(&[("url", JsonValue::String(bad_url.into()))]),
            )
            .is_err(),
            "unsafe url `{bad_url}` must fail closed"
        );
    }

    assert!(
        ControlCommand::from_tool_call("browser.click", &json_args(&[])).is_err(),
        "browser.click without selector or x/y must fail closed"
    );
    assert!(
        ControlCommand::from_tool_call(
            "browser.click",
            &json_args(&[("x", JsonValue::Integer(10))]),
        )
        .is_err(),
        "browser.click with only x must fail closed"
    );
    assert!(
        ControlCommand::from_tool_call(
            "browser.key",
            &json_args(&[
                ("code", JsonValue::String("Space".into())),
                ("duration_ms", JsonValue::Integer(20_000)),
            ]),
        )
        .is_err(),
        "browser.key duration_ms > 10000 must fail closed"
    );
    assert!(
        ControlCommand::from_tool_call(
            "browser.console_logs",
            &json_args(&[("level", JsonValue::String("trace".into()))]),
        )
        .is_err(),
        "browser.console_logs unknown level must fail closed"
    );
    assert!(
        ControlCommand::from_tool_call(
            "browser.dom_snapshot",
            &json_args(&[("max_chars", JsonValue::Integer(0))]),
        )
        .is_err(),
        "browser.dom_snapshot max_chars == 0 must fail closed"
    );

    let mut server = McpServer::new(
        McpPolicy::with_orchestrate(true),
        SimControlServer::new_with_local_session()?,
    );

    let nav1 = extract_tool_payload(&call_tool(
        &mut server,
        901,
        "browser.navigate",
        json_args(&[
            ("url", JsonValue::String("http://127.0.0.1:4173/".into())),
            ("title", JsonValue::String("Local Dev".into())),
        ]),
    )?)?;
    assert_eq!(nav1.get("ok").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        nav1.get("url").and_then(JsonValue::as_str),
        Some("http://127.0.0.1:4173/")
    );
    assert_eq!(
        nav1.get("can_go_back").and_then(JsonValue::as_bool),
        Some(false)
    );

    let nav2 = extract_tool_payload(&call_tool(
        &mut server,
        902,
        "owo_mux_browser_navigate",
        json_args(&[("url", JsonValue::String("https://example.com/game".into()))]),
    )?)?;
    assert_eq!(
        nav2.get("can_go_back").and_then(JsonValue::as_bool),
        Some(true)
    );

    let back = extract_tool_payload(&call_tool(
        &mut server,
        903,
        "browser.back",
        json_args(&[]),
    )?)?;
    assert_eq!(
        back.get("url").and_then(JsonValue::as_str),
        Some("http://127.0.0.1:4173/")
    );
    assert_eq!(
        back.get("can_go_forward").and_then(JsonValue::as_bool),
        Some(true)
    );

    let fwd = extract_tool_payload(&call_tool(
        &mut server,
        904,
        "browser.forward",
        json_args(&[]),
    )?)?;
    assert_eq!(
        fwd.get("url").and_then(JsonValue::as_str),
        Some("https://example.com/game")
    );

    let reloaded = extract_tool_payload(&call_tool(
        &mut server,
        905,
        "browser.reload",
        json_args(&[]),
    )?)?;
    assert_eq!(
        reloaded.get("reloaded").and_then(JsonValue::as_bool),
        Some(true)
    );

    let clicked = extract_tool_payload(&call_tool(
        &mut server,
        906,
        "browser.click",
        json_args(&[("selector", JsonValue::String("#play-btn".into()))]),
    )?)?;
    assert_eq!(
        clicked.get("clicked").and_then(JsonValue::as_bool),
        Some(true)
    );

    let typed = extract_tool_payload(&call_tool(
        &mut server,
        907,
        "browser.type",
        json_args(&[
            ("text", JsonValue::String("hello".into())),
            ("selector", JsonValue::String("input".into())),
        ]),
    )?)?;
    assert_eq!(typed.get("typed_len").and_then(JsonValue::as_i64), Some(5));

    let keyed = extract_tool_payload(&call_tool(
        &mut server,
        908,
        "browser.key",
        json_args(&[
            ("code", JsonValue::String("Space".into())),
            ("duration_ms", JsonValue::Integer(120)),
        ]),
    )?)?;
    assert_eq!(keyed.get("code").and_then(JsonValue::as_str), Some("Space"));

    let scrolled = extract_tool_payload(&call_tool(
        &mut server,
        909,
        "browser.scroll",
        json_args(&[("delta_y", JsonValue::Integer(240))]),
    )?)?;
    assert_eq!(
        scrolled.get("delta_y").and_then(JsonValue::as_i64),
        Some(240)
    );

    let snap = extract_tool_payload(&call_tool(
        &mut server,
        910,
        "browser.dom_snapshot",
        json_args(&[("max_chars", JsonValue::Integer(4096))]),
    )?)?;
    assert_eq!(snap.get("ok").and_then(JsonValue::as_bool), Some(true));

    let logs = extract_tool_payload(&call_tool(
        &mut server,
        911,
        "browser.console_logs",
        json_args(&[("level", JsonValue::String("error".into()))]),
    )?)?;
    assert_eq!(logs.get("count").and_then(JsonValue::as_i64), Some(0));

    let net = extract_tool_payload(&call_tool(
        &mut server,
        912,
        "browser.network_log",
        json_args(&[]),
    )?)?;
    assert_eq!(net.get("count").and_then(JsonValue::as_i64), Some(0));

    let eval_res = extract_tool_payload(&call_tool(
        &mut server,
        913,
        "browser.eval_js",
        json_args(&[("expr", JsonValue::String("1 + 1".into()))]),
    )?)?;
    assert_eq!(
        eval_res.get("value").and_then(JsonValue::as_str),
        Some("sim:1 + 1")
    );

    let shot = extract_tool_payload(&call_tool(
        &mut server,
        914,
        "browser.screenshot",
        json_args(&[]),
    )?)?;
    assert_eq!(shot.get("ok").and_then(JsonValue::as_bool), Some(true));

    let sessions = extract_tool_payload(&call_tool(
        &mut server,
        915,
        "list_sessions",
        json_args(&[]),
    )?)?;
    let first_primitive = sessions
        .get("sessions")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|s| s.get("session_primitive"))
        .and_then(JsonValue::as_str);
    assert_eq!(first_primitive, Some("terminal"));

    let _ = call_tool(
        &mut server,
        916,
        "open_ui_surface",
        json_args(&[("surface", JsonValue::String("mux".into()))]),
    )?;
    let sessions_after = extract_tool_payload(&call_tool(
        &mut server,
        917,
        "list_sessions",
        json_args(&[]),
    )?)?;
    let has_browser_primitive = sessions_after
        .get("sessions")
        .and_then(JsonValue::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|s| {
                s.get("session_primitive").and_then(JsonValue::as_str) == Some("browser")
            })
        });
    assert!(has_browser_primitive);

    Ok(())
}
