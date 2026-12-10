use std::collections::BTreeMap;

use owo_mux_core::{
    BrowserBridgeMessage, BrowserCommand, BrowserConsoleEntry, BrowserConsoleLevel,
    BrowserNetworkEntry, BrowserTelemetryBuffer, CapabilityTier, CenterStageView,
    CockpitController, ControlCommand, ControlServer, Host, HostId, JsonValue,
    MAX_BROWSER_CONSOLE_LOGS, McpPolicy, SimControlServer, build_browser_click_script,
    build_browser_dom_snapshot_script, build_browser_eval_js_script, build_browser_key_script,
    build_browser_scroll_script, build_browser_type_script, center_view_for_session_with_browser,
    default_browser_session_title, parse_browser_bridge_ipc, parse_json, tool_tier_by_name,
    validate_browser_url,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn validate_browser_url_accepts_safe_schemes_and_rejects_unsafe_ones() {
    for valid in [
        "http://127.0.0.1:8080/index.html",
        "http://localhost:3000/app?x=1",
        "https://example.com/path#frag",
        "owo-ui://config/",
        "owo-mux://kanban/",
        "owo-artifact://local/index.html",
    ] {
        assert!(
            validate_browser_url(valid).is_ok(),
            "expected valid URL `{valid}`"
        );
    }

    for invalid in [
        "",
        "   ",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<h1>hi</h1>",
        "http://",
        "https://",
        "http://bad host/path",
        "http://example.com/\nnewline",
        "owo-ui://unknown-surface/",
    ] {
        assert!(
            validate_browser_url(invalid).is_err(),
            "expected invalid URL `{invalid}` to be rejected"
        );
    }

    assert_eq!(
        default_browser_session_title("http://127.0.0.1:8080/game.html"),
        "Browser · 127.0.0.1:8080"
    );
}

#[test]
fn browser_telemetry_buffer_is_bounded_and_filters_by_level() {
    let mut buf = BrowserTelemetryBuffer::new();
    for i in 0..(MAX_BROWSER_CONSOLE_LOGS + 10) {
        buf.push_console(BrowserConsoleEntry {
            level: if i % 2 == 0 {
                BrowserConsoleLevel::Log
            } else {
                BrowserConsoleLevel::Error
            },
            message: format!("msg-{i}"),
            url: "http://127.0.0.1/".into(),
            timestamp_ms: i as u64,
        });
    }
    let all = buf.query_console(None, MAX_BROWSER_CONSOLE_LOGS, false);
    assert_eq!(all.len(), MAX_BROWSER_CONSOLE_LOGS);
    assert_eq!(all[0].message, "msg-10");

    let errors = buf.query_console(Some(BrowserConsoleLevel::Error), 5, true);
    assert_eq!(errors.len(), 5);
    assert!(errors.iter().all(|e| e.level == BrowserConsoleLevel::Error));
    assert!(buf.query_console(None, 10, false).is_empty());

    buf.push_network(BrowserNetworkEntry {
        method: "GET".into(),
        url: "http://127.0.0.1/api".into(),
        status: 200,
        duration_ms: 12,
        error: None,
        timestamp_ms: 1_000,
    });
    let reqs = buf.query_network(10, true);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].status, 200);
    assert!(buf.query_network(10, false).is_empty());
}

#[test]
fn parse_browser_bridge_ipc_decodes_browser_events_and_ignores_builtin_ipc() {
    let console_msg = parse_browser_bridge_ipc(
        r#"{"__owo_browser":"console","level":"warn","message":"hi","url":"http://localhost/","timestamp_ms":42}"#,
    );
    assert!(matches!(
        console_msg,
        Some(BrowserBridgeMessage::Console(BrowserConsoleEntry {
            level: BrowserConsoleLevel::Warn,
            timestamp_ms: 42,
            ..
        }))
    ));

    let eval_msg = parse_browser_bridge_ipc(
        r#"{"__owo_browser":"eval_result","req_id":7,"ok":true,"value":{"count":3},"error":null}"#,
    );
    assert!(matches!(
        eval_msg,
        Some(BrowserBridgeMessage::EvalResult {
            req_id: 7,
            ok: true,
            ..
        })
    ));

    assert!(parse_browser_bridge_ipc(r#"{"type":"ready","surface":"kanban"}"#).is_none());
}

#[test]
fn browser_tool_names_tiers_and_argument_validation() -> TestResult {
    assert_eq!(
        tool_tier_by_name("browser.navigate"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("owo_mux_browser_navigate"),
        Some(CapabilityTier::Customize)
    );
    assert_eq!(
        tool_tier_by_name("browser.eval_js"),
        Some(CapabilityTier::Orchestrate)
    );
    assert_eq!(
        tool_tier_by_name("browser.screenshot"),
        Some(CapabilityTier::Orchestrate)
    );

    let nav_args = parse_json(r#"{"url":"http://127.0.0.1:4173/","title":"WASM Game"}"#)?;
    let cmd = ControlCommand::from_tool_call("browser.navigate", &nav_args)?;
    assert_eq!(cmd.tool_name(), "browser_navigate");
    assert_eq!(cmd.tier(), CapabilityTier::Customize);
    assert_eq!(
        cmd,
        ControlCommand::Browser(BrowserCommand::Navigate {
            url: "http://127.0.0.1:4173/".into(),
            session_id: None,
            title: Some("WASM Game".into()),
        })
    );

    let bad_click = parse_json(r#"{}"#)?;
    assert!(ControlCommand::from_tool_call("browser.click", &bad_click).is_err());

    let click_xy = parse_json(r#"{"x":120,"y":240}"#)?;
    let click_cmd = ControlCommand::from_tool_call("owo_mux_browser_click", &click_xy)?;
    assert_eq!(click_cmd.tier(), CapabilityTier::Orchestrate);

    let click_js = build_browser_click_script(1, Some("#btn"), None, None);
    assert!(click_js.contains("#btn"));
    assert!(build_browser_type_script(2, "hello", Some("input"), true).contains("hello"));
    assert!(build_browser_key_script(3, "Space", Some(" "), 150).contains("Space"));
    assert!(build_browser_scroll_script(4, None, None, None, 0, 300).contains("300"));
    assert!(build_browser_dom_snapshot_script(5, None, 2048).contains("2048"));
    assert!(build_browser_eval_js_script(6, "1 + 1").contains("1 + 1"));
    Ok(())
}

#[test]
fn browser_session_lifecycle_and_coupled_driver_state_in_sim_server() -> TestResult {
    let local = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    let (sid, created) = controller.open_browser_session(
        &local,
        "http://127.0.0.1:9000/".into(),
        Some("Fixture".into()),
    )?;
    assert!(created);
    assert!(controller.is_webview_session(sid));
    assert_eq!(controller.browser_url(sid), Some("http://127.0.0.1:9000/"));

    let view =
        center_view_for_session_with_browser(controller.session(sid), controller.browser_url(sid));
    assert_eq!(
        view,
        CenterStageView::BrowserSession {
            session_id: sid,
            url: "http://127.0.0.1:9000/".into(),
            title: "Fixture".into(),
        }
    );
    controller.close_session(sid)?;
    assert_eq!(controller.browser_url(sid), None);

    let mut server = SimControlServer::new_with_local_session()?;
    let initial = server.execute(ControlCommand::GetState)?;
    assert_eq!(
        initial
            .get("coupled_driver_active")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let nav_res = server.execute(ControlCommand::Browser(BrowserCommand::Navigate {
        url: "http://127.0.0.1:9000/".into(),
        session_id: None,
        title: Some("Local App".into()),
    }))?;
    assert_eq!(
        nav_res
            .get("coupled_driver_active")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let after = server.execute(ControlCommand::GetState)?;
    assert_eq!(
        after
            .get("coupled_driver_active")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        after
            .get("center_view")
            .and_then(|v| v.get("kind"))
            .and_then(JsonValue::as_str),
        Some("browser_session")
    );

    let _policy_check = McpPolicy::default();
    let _empty_args = BTreeMap::<String, JsonValue>::new();
    Ok(())
}
