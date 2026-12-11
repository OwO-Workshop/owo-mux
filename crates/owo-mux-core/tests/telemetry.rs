#![cfg(feature = "sim")]

use owo_mux_core::{
    BuddyStateController, CockpitRuntime, ContextUsageLevel, CoreError, FOOTER_TELEMETRY_TAIL_ROWS,
    Host, HostId, ProgramStatusEvent, ProgramStatusState, SessionBackend, SessionProcessLiveness,
    SessionSpawnConfig, SessionTelemetry, SimSessionBackend, SimTerminalBackend,
    TELEMETRY_POLL_INTERVAL_MS, TerminalBackend, TerminalEvent, TerminalRgb, TerminalSize,
    ThemeColors, ThemePreset, execute_get_session_status, execute_list_sessions,
    merge_session_telemetry, parse_footer_telemetry,
};

fn build_sim_runtime() -> Result<CockpitRuntime<SimSessionBackend, SimTerminalBackend>, CoreError> {
    let size = TerminalSize::new(100, 24, 8, 16)?;
    let local_host = Host::local(HostId::new("local"), "Local");
    Ok(CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        size,
        |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
    ))
}

fn rgb_from_hex(hex: u32) -> TerminalRgb {
    TerminalRgb {
        r: ((hex >> 16) & 0xFF) as u8,
        g: ((hex >> 8) & 0xFF) as u8,
        b: (hex & 0xFF) as u8,
    }
}

fn relative_luminance(rgb: TerminalRgb) -> f64 {
    fn linear(channel: u8) -> f64 {
        let s = f64::from(channel) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

fn wcag_contrast_ratio(a: u32, b: u32) -> f64 {
    let luminance_a = relative_luminance(rgb_from_hex(a));
    let luminance_b = relative_luminance(rgb_from_hex(b));
    let (lighter, darker) = if luminance_a >= luminance_b {
        (luminance_a, luminance_b)
    } else {
        (luminance_b, luminance_a)
    };
    (lighter + 0.05) / (darker + 0.05)
}

#[test]
fn context_usage_level_classifies_all_threshold_boundaries() {
    assert_eq!(ContextUsageLevel::from_percent(0), ContextUsageLevel::Low);
    assert_eq!(ContextUsageLevel::from_percent(29), ContextUsageLevel::Low);
    assert_eq!(
        ContextUsageLevel::from_percent(30),
        ContextUsageLevel::Moderate
    );
    assert_eq!(
        ContextUsageLevel::from_percent(59),
        ContextUsageLevel::Moderate
    );
    assert_eq!(ContextUsageLevel::from_percent(60), ContextUsageLevel::High);
    assert_eq!(
        ContextUsageLevel::from_percent(100),
        ContextUsageLevel::High
    );
}

#[test]
fn footer_parser_extracts_context_percent_across_all_agent_formats() {
    let cases: [(&str, Option<u8>); 20] = [
        ("opus 4.6 │ ctx 27% │ main", Some(27)),
        ("claude │ ctx: 42% │ ready", Some(42)),
        ("agy │ ctx 27.4% │ 0m", Some(27)),
        ("agy │ ctx 27.5% │ 0m", Some(28)),
        ("agy │ ctx: 59.6% │ 0m", Some(60)),
        ("ctx 0%", Some(0)),
        ("ctx 100.0%", Some(100)),
        ("45% context used", Some(45)),
        ("59.5% context used", Some(60)),
        ("Context: 33%", Some(33)),
        ("sonnet 4.5 • 48% used • $0.12", Some(48)),
        ("73% context left · ? for shortcuts", Some(27)),
        ("Context left until auto-compact: 18%", Some(82)),
        ("context left: 40%", Some(60)),
        ("gpt-5.4 high · 62% left · ~/code", Some(38)),
        ("context: 25% left", Some(75)),
        ("ctx 73% left", Some(27)),
        ("ctx: 25% left", Some(75)),
        ("ctx left: 18%", Some(82)),
        ("context left (at 12:30): 18%", Some(82)),
    ];

    for (line, expected) in cases {
        let parsed = parse_footer_telemetry(&[line.to_string()]);
        assert_eq!(
            parsed.context_used_percent, expected,
            "failed context % parse for line: {line:?}"
        );
    }
}

#[test]
fn footer_parser_extracts_subagent_counts_across_all_agent_formats() {
    let cases: [(&str, Option<u16>); 16] = [
        ("opus │ ctx 27% │ 2 subagents", Some(2)),
        ("1 subagent running", Some(1)),
        ("0 subagents", Some(0)),
        ("subagent: 1", Some(1)),
        ("subagents: 4", Some(4)),
        ("opus │ ctx 34% │ sub 3", Some(3)),
        ("opus │ ctx 34% │ sub: 3", Some(3)),
        ("2 local agents · ↓ to manage", Some(2)),
        ("1 local agent", Some(1)),
        ("3 task agents", Some(3)),
        ("2 background agents", Some(2)),
        ("4 running agents", Some(4)),
        ("2 active agents", Some(2)),
        ("2 running subagents", Some(2)),
        ("opus │ ctx 27% │ 2 agents", Some(2)),
        ("5 agents", Some(5)),
    ];

    for (line, expected) in cases {
        let parsed = parse_footer_telemetry(&[line.to_string()]);
        assert_eq!(
            parsed.active_subagents, expected,
            "failed subagent parse for line: {line:?}"
        );
    }
}

#[test]
fn footer_parser_prefers_bottom_rows_and_rejects_scrollback_false_positives() {
    let multi_row = vec![
        "opus │ ctx 12% │ 1 subagent".to_string(),
        "normal output line".to_string(),
        "opus │ ctx 64%".to_string(),
        "3 local agents · ↓ to manage".to_string(),
    ];
    assert_eq!(
        parse_footer_telemetry(&multi_row),
        SessionTelemetry {
            context_used_percent: Some(64),
            active_subagents: Some(3),
            ..SessionTelemetry::default()
        }
    );

    let false_positives = [
        "/dev/disk3s1 85% used /workspace",
        "| /dev/disk3s1 | 85% used |",
        "• Disk is 85% used",
        "Battery: 40% left",
        "context left │ cpu: 90%",
        "sub 2 from total",
        "myctx 45%",
        "ctx 101%",
        "ctx 100.5%",
        "ctx -5%",
        "Fixed a race between 2 agents",
        "I spawned 3 agents to review",
        "1 agent per worktree",
        "1,002 agents",
        "v2 agents",
        "-3 agents",
        "1.5 agents",
        "2 agents_total",
        "99999 subagents",
        "test result: ok. 120 passed; 0 failed",
    ];
    for line in false_positives {
        assert_eq!(
            parse_footer_telemetry(&[line.to_string()]),
            SessionTelemetry::default(),
            "unexpected false positive on line: {line:?}"
        );
    }
}

#[test]
fn osc_7501_parses_standalone_combined_chunked_and_tmux_dcs_telemetry() -> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    for byte in b"\x1b]7501;ctx=42:subagents=2\x1b\\" {
        terminal.feed_bytes(&[*byte])?;
    }
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::SessionTelemetry(SessionTelemetry {
            context_used_percent: Some(42),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })]
    );

    terminal.feed_bytes(
        b"\x1b]7501;state=working:ctx=67:subagents=3\x07\x1bPtmux;\x1b\x1b]7501;ctx=100:subagents=0\x07\x1b\\\x1b]7501;ctx=101:subagents=99999\x07\x1b]7501;ctx=+42:subagents=+2\x07",
    )?;
    assert_eq!(
        terminal.drain_events(),
        vec![
            TerminalEvent::ProgramStatus(ProgramStatusEvent {
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                message: None,
            }),
            TerminalEvent::SessionTelemetry(SessionTelemetry {
                context_used_percent: Some(67),
                active_subagents: Some(3),
                ..SessionTelemetry::default()
            }),
            TerminalEvent::SessionTelemetry(SessionTelemetry {
                context_used_percent: Some(100),
                active_subagents: Some(0),
                ..SessionTelemetry::default()
            }),
        ]
    );
    Ok(())
}

#[test]
fn runtime_layer1_osc_overrides_layer2_footer_and_clears_on_lifecycle_transitions()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("claude".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;

    runtime.session_backend_mut().push_output(
        session_id,
        b"opus 4.6 \xe2\x94\x82 ctx 28.4% \xe2\x94\x82 2 subagents\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(1_000)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(28),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"opus 4.6 \xe2\x94\x82 ctx 55% \xe2\x94\x82 4 subagents\r\n".to_vec(),
    )?;
    let _ = runtime.pump_events_at(1_000 + TELEMETRY_POLL_INTERVAL_MS - 1)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(28),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    assert!(runtime.pump_events_at(1_000 + TELEMETRY_POLL_INTERVAL_MS)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(55),
            active_subagents: Some(4),
            ..SessionTelemetry::default()
        })
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=72\x07".to_vec())?;
    assert!(runtime.pump_events_at(2_100)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(72),
            active_subagents: Some(4),
            ..SessionTelemetry::default()
        })
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"opus 4.6 \xe2\x94\x82 ctx 19% \xe2\x94\x82 1 subagent\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(2_600)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(72),
            active_subagents: Some(1),
            ..SessionTelemetry::default()
        })
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;state=clear\x07".to_vec())?;
    assert!(runtime.pump_events_at(3_200)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b[2JContext left until auto-compact: 25%\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(3_800)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(75),
            active_subagents: None,
            ..SessionTelemetry::default()
        })
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]133;D;0\x07user@local % ".to_vec())?;
    assert!(runtime.pump_events_at(4_400)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]133;C\x07opus \xe2\x94\x82 ctx 31% \xe2\x94\x82 2 local agents\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(5_000)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(31),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .push_output(session_id, b"user@local % ".to_vec())?;
    assert!(runtime.pump_events_at(5_600)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=61:subagents=2\x07".to_vec())?;
    assert!(runtime.pump_events_at(6_200)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(61),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    runtime
        .session_backend_mut()
        .push_exit(session_id, Some(0))?;
    assert!(runtime.pump_events_at(6_800)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    Ok(())
}

#[test]
fn runtime_scans_adopted_remote_panes_and_ignores_scrolled_off_scrollback() -> Result<(), CoreError>
{
    let mut runtime = build_sim_runtime()?;
    let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");
    let remote_host_id = remote_host.id.clone();
    runtime.register_host(remote_host)?;

    let adopted_id = runtime.adopt_session(&remote_host_id, "devbox-claude".into(), None)?;
    let viewport = runtime.viewport_size();
    runtime
        .session_backend_mut()
        .spawn_session(SessionSpawnConfig {
            session_id: adopted_id,
            host_id: remote_host_id,
            title: Some("devbox-claude".into()),
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: viewport,
            extra_env: Default::default(),
        })?;

    let mut scrollback_only = String::from("opus │ ctx 88% │ 5 subagents\r\n");
    for idx in 0..FOOTER_TELEMETRY_TAIL_ROWS {
        scrollback_only.push_str(&format!("build log line {idx}\r\n"));
    }
    runtime
        .session_backend_mut()
        .push_output(adopted_id, scrollback_only.into_bytes())?;
    let _ = runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime.session_backend_mut().push_output(
        adopted_id,
        b"gpt-5.4 \xc2\xb7 35% context left \xc2\xb7 2 running agents\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(1_600)?);
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(65),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    Ok(())
}

#[test]
fn control_session_json_exposes_nullable_context_and_subagent_fields() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("agy".into(), None)?;
    let buddies = BuddyStateController::new();

    let initial_status = execute_get_session_status(runtime.controller(), &buddies, 0, session_id)
        .map_err(|err| CoreError::backend("get_session_status", err.to_string()))?;
    assert_eq!(
        initial_status.get("context_used_percent"),
        Some(&owo_mux_core::JsonValue::Null)
    );
    assert_eq!(
        initial_status.get("active_subagents"),
        Some(&owo_mux_core::JsonValue::Null)
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=47:subagents=3\x07".to_vec())?;
    runtime.pump_events_at(1_000)?;

    let live_status = execute_get_session_status(runtime.controller(), &buddies, 1_000, session_id)
        .map_err(|err| CoreError::backend("get_session_status", err.to_string()))?;
    assert_eq!(
        live_status.get("context_used_percent"),
        Some(&owo_mux_core::JsonValue::Integer(47))
    );
    assert_eq!(
        live_status.get("active_subagents"),
        Some(&owo_mux_core::JsonValue::Integer(3))
    );

    let list_payload = execute_list_sessions(runtime.controller(), &buddies, 1_000, None, None);
    let first = list_payload
        .get("sessions")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| CoreError::backend("list_sessions", "missing first session"))?;
    assert_eq!(
        first.get("context_used_percent"),
        Some(&owo_mux_core::JsonValue::Integer(47))
    );
    assert_eq!(
        first.get("active_subagents"),
        Some(&owo_mux_core::JsonValue::Integer(3))
    );

    Ok(())
}

#[test]
fn theme_presets_expose_high_contrast_context_warn_token() -> Result<(), CoreError> {
    for preset in ThemePreset::ALL {
        let colors = ThemeColors::from_preset(preset);
        if preset == ThemePreset::OwoBrass {
            assert_eq!(
                colors.context_warn, 0xE3B341,
                "expected OwO Brass context_warn to match Working Amber token #E3B341"
            );
        } else {
            assert_ne!(
                colors.context_warn, colors.status_attention,
                "expected dedicated orange context_warn distinct from status_attention in {preset:?}"
            );
        }
        assert_ne!(
            colors.context_warn, colors.status_error,
            "expected dedicated orange context_warn distinct from status_error in {preset:?}"
        );
        let warn_contrast = wcag_contrast_ratio(colors.context_warn, colors.bg_window);
        assert!(
            warn_contrast >= 4.5,
            "expected WCAG AA (>= 4.5) contrast for context_warn on bg_window in {preset:?}, got {warn_contrast:.2}"
        );
        let subagent_contrast = wcag_contrast_ratio(colors.border_accent, colors.bg_window);
        assert!(
            subagent_contrast >= 4.5,
            "expected WCAG AA (>= 4.5) contrast for border_accent on bg_window in {preset:?}, got {subagent_contrast:.2}"
        );
        let terminal_contrast = wcag_contrast_ratio(colors.terminal_fg, colors.terminal_bg);
        assert!(
            terminal_contrast >= 7.0,
            "expected WCAG AAA (>= 7.0) contrast for terminal_fg on terminal_bg in {preset:?}, got {terminal_contrast:.2}"
        );
        assert!(
            colors.to_json().get("context_warn").is_some(),
            "expected context_warn in ThemeColors::to_json() for {preset:?}"
        );
    }

    let sim = owo_mux_core::SimControlServer::new_with_local_session()?;
    let mut mcp = owo_mux_core::McpServer::new(owo_mux_core::McpPolicy::default(), sim);
    let req = r##"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"set_theme","arguments":{"preset":"monochrome_light","overrides":{"context_warn":"#FF7700","terminal_bg":"#F5F5F5"}}}}"##;
    let reply = mcp.handle_json_line(req);
    assert!(reply.is_some(), "expected JSON-RPC reply from set_theme");
    assert_eq!(mcp.backend().theme_colors().context_warn, 0xFF7700);
    assert_eq!(mcp.backend().theme_colors().terminal_bg, 0xF5F5F5);
    Ok(())
}

#[test]
fn runtime_re_dirties_on_idle_to_active_transition_clears_on_error_and_rejects_unknown_session()
-> Result<(), CoreError> {
    let mut controller =
        owo_mux_core::CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let missing_id = owo_mux_core::SessionId::new(999);
    assert_eq!(
        controller.set_session_telemetry(
            missing_id,
            SessionTelemetry {
                context_used_percent: Some(42),
                active_subagents: Some(1),
                ..SessionTelemetry::default()
            }
        ),
        Err(CoreError::UnknownSession(missing_id))
    );

    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("claude".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    let _ = runtime.pump_events_at(1_000)?;

    runtime.session_backend_mut().push_output(
        session_id,
        b"opus \xe2\x94\x82 ctx 44% \xe2\x94\x82 2 subagents\r\n".to_vec(),
    )?;
    let _ = runtime.pump_events_at(1_100)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    assert!(runtime.pump_events_at(1_600)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(44),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=80:subagents=3\x07".to_vec())?;
    assert!(runtime.pump_events_at(1_700)?);
    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]133;C\x07\x1b[2Jworking...\r\n".to_vec())?;
    assert!(runtime.pump_events_at(2_200)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=65\x07".to_vec())?;
    assert!(runtime.pump_events_at(2_300)?);
    runtime
        .session_backend_mut()
        .push_error(session_id, "pty disconnect")?;
    let err = runtime.pump_events_at(2_400);
    assert!(err.is_err());
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );

    Ok(())
}

#[test]
fn runtime_footer_telemetry_uses_configured_agent_profile_keywords() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let registry = owo_mux_core::AgentRegistry::parse_toml(
        r#"
[agents.mybot]
command = "mybot"
telemetry_keywords = ["mybot-status"]
"#,
    )?;
    runtime.set_extra_telemetry_keywords(registry.all_telemetry_keywords());
    let session_id = runtime.spawn_local_session("mybot".into(), None)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime.session_backend_mut().push_output(
        session_id,
        b"mybot-status | 37% used | 2 agents\r\n".to_vec(),
    )?;
    assert!(runtime.pump_events_at(1_000)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(37),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );
    Ok(())
}

#[test]
fn footer_parser_counts_stacked_agy_agent_tray_rows_and_respects_14_row_tail() {
    assert_eq!(FOOTER_TELEMETRY_TAIL_ROWS, 14);

    let one_agent = vec![
        "● Agent(self: Ticket #42 Worker) · Model X  Reading file · 4m52s".to_string(),
        "────────────────────────────────────────".to_string(),
        ">".to_string(),
        "agy · ctx 31% · main".to_string(),
    ];
    assert_eq!(
        parse_footer_telemetry(&one_agent),
        SessionTelemetry {
            context_used_percent: Some(31),
            active_subagents: Some(1),
            ..SessionTelemetry::default()
        }
    );

    let two_agents = vec![
        "● Agent(self: Ticket #42 Worker) · Model X  Reading file · 4m52s".to_string(),
        "• Agent(research: Schema Audit) · Model X  Running command · 1m05s".to_string(),
        "────────────────────────────────────────".to_string(),
        ">".to_string(),
        "agy · ctx 44% · main".to_string(),
    ];
    assert_eq!(
        parse_footer_telemetry(&two_agents),
        SessionTelemetry {
            context_used_percent: Some(44),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        }
    );

    let three_agents = vec![
        "● Agent(self: Worker 1) · Model X  Reading file · 4m52s".to_string(),
        "• Agent(research: Worker 2) · Model X  Running command · 2m10s".to_string(),
        "◉ Agent(self: Worker 3) · Model X  Working · 0m19s".to_string(),
        "────────────────────────────────────────".to_string(),
        "".to_string(),
        "".to_string(),
        "".to_string(),
        ">".to_string(),
        "────────────────────────────────────────".to_string(),
        "agy · ctx 58% · main".to_string(),
    ];
    assert_eq!(
        parse_footer_telemetry(&three_agents),
        SessionTelemetry {
            context_used_percent: Some(58),
            active_subagents: Some(3),
            ..SessionTelemetry::default()
        }
    );

    let explicit_numeric_wins = vec![
        "● Agent(self: Worker 1) · Model X  Reading file · 1m10s".to_string(),
        "opus 4.6 │ ctx 22% │ 4 subagents".to_string(),
    ];
    assert_eq!(
        parse_footer_telemetry(&explicit_numeric_wins),
        SessionTelemetry {
            context_used_percent: Some(22),
            active_subagents: Some(4),
            ..SessionTelemetry::default()
        }
    );

    let prose_false_positives = [
        "• Agent(s) run independently in each worktree",
        "● agent(s) finished earlier",
        "● Agent()",
        "bullet list about Agent(foo)",
    ];
    for line in prose_false_positives {
        assert_eq!(
            parse_footer_telemetry(&[line.to_string()]),
            SessionTelemetry::default(),
            "unexpected subagent match for prose line: {line:?}"
        );
    }
}

#[test]
fn runtime_fallback_context_percent_defers_to_osc_and_footer_and_clears_on_idle_shell()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("agy".into(), None)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;

    assert!(!runtime.has_primary_context_telemetry(session_id));
    assert!(runtime.set_session_fallback_context_percent(session_id, Some(36), 1_000)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(36),
            active_subagents: None,
            ..SessionTelemetry::default()
        })
    );

    runtime.session_backend_mut().push_output(
        session_id,
        b"agy \xc2\xb7 ctx 51% \xc2\xb7 main\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_500)?;
    assert!(runtime.has_primary_context_telemetry(session_id));
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.context_used_percent),
        Some(Some(51))
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b[2J\x1b[Hready\r\n".to_vec())?;
    runtime.pump_events_at(2_100)?;
    assert!(runtime.has_primary_context_telemetry(session_id));
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.context_used_percent),
        Some(Some(51))
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]7501;ctx=72\x07".to_vec())?;
    runtime.pump_events_at(2_200)?;
    assert!(runtime.has_primary_context_telemetry(session_id));
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.context_used_percent),
        Some(Some(72))
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]133;D;0\x07$ ".to_vec())?;
    runtime.pump_events_at(2_600)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.clone()),
        Some(SessionTelemetry::default())
    );
    assert!(!runtime.set_session_fallback_context_percent(session_id, Some(40), 2_700)?);
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|session| session.telemetry.clone()),
        Some(SessionTelemetry::default())
    );
    Ok(())
}

#[test]
fn footer_parser_rejects_ctx_percent_in_logs_diffs_and_code_while_preserving_statuslines() {
    let non_statusline_pollution = [
        "+ ctx 50% in status bar",
        "- ctx: 42% removed",
        "+ opus 4.6 │ ctx 50% │ main",
        "- agy · ctx 50% · main",
        "Error: ctx 50% exceeded",
        "WARN context: 42% reached threshold",
        "ctx 50% in terminal stdout",
        "context: 42% in build log",
        r#"assert_eq!(parse("ctx 50%"), Some(50));"#,
        "// BUG-5a: logs mentioning ctx 50% hijack ctx%",
        "/* context: 42% comment */",
        "@@ -10,4 +10,5 @@ ctx 50%",
        "+ ctx 50%",
        "let label = \"ctx 50%\";",
    ];
    for line in non_statusline_pollution {
        assert_eq!(
            parse_footer_telemetry(&[line.to_string()]),
            SessionTelemetry::default(),
            "expected non-statusline line to NOT hijack context_used_percent: {line:?}"
        );
    }

    let genuine_statuslines: [(&str, Option<u8>); 7] = [
        ("opus 4.6 │ ctx 27% │ main", Some(27)),
        ("agy · ctx 31% · main", Some(31)),
        ("model | ctx 42% | 5h 18%", Some(42)),
        ("codex • ctx: 55% • 7d 20%", Some(55)),
        ("tokens | ctx 64% | subagents 2", Some(64)),
        ("ctx 0%", Some(0)),
        ("Context: 33%", Some(33)),
    ];
    for (line, expected) in genuine_statuslines {
        assert_eq!(
            parse_footer_telemetry(&[line.to_string()]).context_used_percent,
            expected,
            "expected genuine statusline row to parse: {line:?}"
        );
    }
}

#[test]
fn merge_session_telemetry_preserves_rich_fields_per_field_and_formats_usd() {
    let structured_store = SessionTelemetry {
        context_used_percent: Some(36),
        active_subagents: None,
        model_label: Some("Gemini 2.5 Pro".into()),
        effort_label: Some("high".into()),
        context_tokens: Some(82_297),
        context_window: Some(1_000_000),
        session_cost_microdollars: Some(420_000),
        quota_pool_label: Some("5h pool".into()),
    };
    let footer_update = SessionTelemetry {
        context_used_percent: Some(51),
        active_subagents: Some(2),
        ..SessionTelemetry::default()
    };

    let merged = merge_session_telemetry(footer_update, structured_store.clone());
    assert_eq!(merged.context_used_percent, Some(51));
    assert_eq!(merged.active_subagents, Some(2));
    assert_eq!(merged.model_label.as_deref(), Some("Gemini 2.5 Pro"));
    assert_eq!(merged.effort_label.as_deref(), Some("high"));
    assert_eq!(merged.context_tokens, Some(82_297));
    assert_eq!(merged.context_window, Some(1_000_000));
    assert_eq!(merged.session_cost_microdollars, Some(420_000));
    assert_eq!(merged.quota_pool_label.as_deref(), Some("5h pool"));
    assert_eq!(merged.format_usd().as_deref(), Some("$0.42"));
    assert!(!merged.is_empty());

    let primary_rich = SessionTelemetry {
        model_label: Some("Opus 4.6".into()),
        session_cost_microdollars: Some(1_235_000),
        ..SessionTelemetry::default()
    };
    let override_merged = merge_session_telemetry(primary_rich, structured_store);
    assert_eq!(override_merged.context_used_percent, Some(36));
    assert_eq!(override_merged.model_label.as_deref(), Some("Opus 4.6"));
    assert_eq!(override_merged.effort_label.as_deref(), Some("high"));
    assert_eq!(override_merged.format_usd().as_deref(), Some("$1.24"));

    assert_eq!(SessionTelemetry::default().format_usd(), None);
    assert!(SessionTelemetry::default().is_empty());
    assert_eq!(
        SessionTelemetry {
            session_cost_microdollars: Some(0),
            ..SessionTelemetry::default()
        }
        .format_usd()
        .as_deref(),
        Some("$0.00")
    );
    assert_eq!(
        SessionTelemetry {
            session_cost_microdollars: Some(12_050_000),
            ..SessionTelemetry::default()
        }
        .format_usd()
        .as_deref(),
        Some("$12.05")
    );
}

#[test]
fn runtime_preserves_last_good_footer_context_across_transient_overlays_and_clears_on_signal_0()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let session_id = runtime.spawn_local_session("codex".into(), None)?;
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;

    runtime.session_backend_mut().push_output(
        session_id,
        b"codex \xe2\x94\x82 ctx 44% \xe2\x94\x82 2 subagents\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(44),
            active_subagents: Some(2),
            ..SessionTelemetry::default()
        })
    );

    // Transient modal/menu hides the statusline while the agent process is still running.
    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b[2J\x1b[HSelect a model:\r\n> gpt-5.3-codex\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000 + TELEMETRY_POLL_INTERVAL_MS)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(44),
            active_subagents: None,
            ..SessionTelemetry::default()
        })
    );

    // Partial footer update (subagents visible without ctx%) retains last-good ctx%.
    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b[2J\x1b[Hcodex \xe2\x94\x82 3 subagents\r\n".to_vec(),
    )?;
    runtime.pump_events_at(1_000 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry {
            context_used_percent: Some(44),
            active_subagents: Some(3),
            ..SessionTelemetry::default()
        })
    );

    // Exiting the agent to an idle shell (Signal 0) immediately clears telemetry.
    runtime.session_backend_mut().set_liveness(
        session_id,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime.pump_events_at(3_000)?;
    assert_eq!(
        runtime
            .controller()
            .session(session_id)
            .map(|s| s.telemetry.clone()),
        Some(SessionTelemetry::default())
    );
    Ok(())
}

#[test]
fn footer_percent_suffix_does_not_confuse_5h_or_7d_quota_left_with_context_percent() {
    let quota_only = vec!["gpt-5.4 high · 5h 80% left · 7d 60% left · ~/code".to_string()];
    assert_eq!(
        parse_footer_telemetry(&quota_only).context_used_percent,
        None,
        "5h/7d quota % left must not be misread as context %"
    );

    let quota_colon_only = vec!["codex │ 5h: 75% left │ 7d: 40% used │ ~/code".to_string()];
    assert_eq!(
        parse_footer_telemetry(&quota_colon_only).context_used_percent,
        None
    );

    let quota_then_context =
        vec!["gpt-5.4 high · 5h 80% left · 7d 60% left · 42% left · ~/code".to_string()];
    assert_eq!(
        parse_footer_telemetry(&quota_then_context).context_used_percent,
        Some(58),
        "bare context % left after 5h/7d quota tokens must still parse"
    );

    let quota_then_explicit_context =
        vec!["gpt-5.4 · 5h 80% left · 35% context left".to_string()];
    assert_eq!(
        parse_footer_telemetry(&quota_then_explicit_context).context_used_percent,
        Some(65)
    );
}

#[test]
fn footer_token_ratio_parser_extracts_grok_context_percent_and_rejects_noise() {
    use owo_mux_core::{DetectedAgentKind, parse_footer_telemetry_and_agent};

    let grok_1m = vec!["grok-4.3 · 18k / 1.0M · ~/repo".to_string()];
    let parsed_1m = parse_footer_telemetry_and_agent(&grok_1m);
    assert_eq!(parsed_1m.detected_agent, Some(DetectedAgentKind::Grok));
    assert_eq!(parsed_1m.telemetry.context_used_percent, Some(2));
    assert_eq!(parsed_1m.telemetry.context_tokens, Some(18_000));
    assert_eq!(parsed_1m.telemetry.context_window, Some(1_000_000));

    let grok_500k = vec!["grok-4.5 │ 250k / 500k │ ~/repo".to_string()];
    let parsed_500k = parse_footer_telemetry(&grok_500k);
    assert_eq!(parsed_500k.context_used_percent, Some(50));
    assert_eq!(parsed_500k.context_tokens, Some(250_000));
    assert_eq!(parsed_500k.context_window, Some(500_000));

    let decimal_k = vec!["grok-build-0.1 · 12.8k / 256k".to_string()];
    let parsed_dec = parse_footer_telemetry(&decimal_k);
    assert_eq!(parsed_dec.context_used_percent, Some(5));
    assert_eq!(parsed_dec.context_tokens, Some(12_800));
    assert_eq!(parsed_dec.context_window, Some(256_000));

    let standalone = vec!["64k / 256k".to_string()];
    let parsed_standalone = parse_footer_telemetry(&standalone);
    assert_eq!(parsed_standalone.context_used_percent, Some(25));
    assert_eq!(parsed_standalone.context_tokens, Some(64_000));
    assert_eq!(parsed_standalone.context_window, Some(256_000));

    // Step counters, URLs, diffs, and plain prose must not false-trigger.
    for noise in [
        "step 3 / 10 · running tests",
        "https://example.com/18k/1.0M",
        "grok-4.3 · 18k/1.0M/foo",
        "+ grok-4.3 · 18k / 1.0M",
        "transferred 18k / 1.0M bytes in log line",
    ] {
        let parsed = parse_footer_telemetry(&[noise.to_string()]);
        assert_eq!(
            parsed.context_used_percent, None,
            "unexpected token-ratio match on `{noise}`"
        );
    }
}

#[test]
fn big_five_footer_telemetry_and_agent_detection_cover_all_harnesses() {
    use owo_mux_core::{
        DetectedAgentKind, is_builtin_statusline_keyword, parse_footer_telemetry_and_agent,
    };

    assert!(is_builtin_statusline_keyword("kimi"));
    assert!(is_builtin_statusline_keyword("kimi-cli"));
    assert!(is_builtin_statusline_keyword("kimi-"));

    let cases: [(&str, DetectedAgentKind, u8, Option<u16>); 5] = [
        (
            "Claude Opus 4.6 │ ctx 42% │ 2 subagents │ 5h 18% · 7d 31%",
            DetectedAgentKind::ClaudeCode,
            42,
            Some(2),
        ),
        (
            "Antigravity │ ctx: 28% │ 1 agent",
            DetectedAgentKind::GeminiAntigravity,
            28,
            Some(1),
        ),
        (
            "gpt-5.4 high · 84% left · ~/owo-mux",
            DetectedAgentKind::Codex,
            16,
            None,
        ),
        (
            "grok-4.3 · 18k / 1.0M · ~/owo-mux",
            DetectedAgentKind::Grok,
            2,
            None,
        ),
        (
            "kimi-k2 · context: 31% · ~/owo-mux",
            DetectedAgentKind::Kimi,
            31,
            None,
        ),
    ];

    for (footer, expected_agent, expected_ctx, expected_subagents) in cases {
        let parsed = parse_footer_telemetry_and_agent(&[footer.to_string()]);
        assert_eq!(
            parsed.detected_agent,
            Some(expected_agent),
            "wrong agent for footer `{footer}`"
        );
        assert_eq!(
            parsed.telemetry.context_used_percent,
            Some(expected_ctx),
            "wrong ctx% for footer `{footer}`"
        );
        assert_eq!(
            parsed.telemetry.active_subagents, expected_subagents,
            "wrong subagents for footer `{footer}`"
        );
    }
}
