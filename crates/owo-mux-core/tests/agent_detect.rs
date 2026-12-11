#![cfg(feature = "sim")]

use std::collections::{BTreeMap, HashSet};

use owo_mux_core::{
    AGENT_BUDDY_FRAME_COUNT, ArtifactStateSnapshot, BIG_FIVE_HARNESSES, BuddyError, BuddyIconId,
    BuddyPose, BuddyStateController, CockpitRuntime, CockpitStateSnapshot, CommandClassification,
    CoreError, DetectedAgentKind, DispatchLauncherSnapshot, FileDropQuoting, HarnessScrollBehavior,
    Host, HostConnectionStatus, HostId, IconPackId, KeepAliveController, PowerEnvironment,
    PowerSource, SessionAgentDetector, SessionBackend, SessionIconContext, SessionProcessLiveness,
    SettingsStateSnapshot, SimPowerAssertion, SimSessionBackend, SimTerminalBackend, StandardBuddy,
    TELEMETRY_POLL_INTERVAL_MS, TerminalSize, ThemeColors, ThemePreset, TicketFilter,
    TicketSyncPhase, TicketsStateSnapshot, UiStateSnapshot, WindowsStateSnapshot,
    classify_foreground_command, classify_title, encode_list_panes, execute_get_session_status,
    execute_list_sessions, parse_footer_telemetry_and_agent, parse_pane_row,
    serialize_cockpit_state,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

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
fn pack3_agent_registry_wire_ids_dense_indices_and_context_resolution() -> TestResult {
    assert_eq!(DetectedAgentKind::default(), DetectedAgentKind::Shell);
    assert_eq!(AGENT_BUDDY_FRAME_COUNT, 8);
    assert_eq!(
        DetectedAgentKind::ALL,
        [
            DetectedAgentKind::ClaudeCode,
            DetectedAgentKind::GeminiAntigravity,
            DetectedAgentKind::GeminiCli,
            DetectedAgentKind::Codex,
            DetectedAgentKind::Grok,
            DetectedAgentKind::Kimi,
            DetectedAgentKind::OpenCli,
            DetectedAgentKind::Shell,
        ]
    );
    assert_eq!(
        IconPackId::ALL,
        [IconPackId::OwOStandard, IconPackId::Agent]
    );
    assert_eq!(IconPackId::Agent.index(), 1);
    assert_eq!(IconPackId::Agent.slug(), "agent");
    assert_eq!(IconPackId::Agent.label(), "Agent (Auto)");
    assert_eq!(IconPackId::parse("agent"), Ok(IconPackId::Agent));
    assert_eq!(IconPackId::parse("Agent (Auto)"), Ok(IconPackId::Agent));
    assert_eq!(IconPackId::parse("auto"), Ok(IconPackId::Agent));

    assert_eq!(
        BuddyIconId::TOTAL_COUNT,
        StandardBuddy::ALL.len() + DetectedAgentKind::ALL.len()
    );
    assert_eq!(
        IconPackId::Agent.icons().len(),
        DetectedAgentKind::ALL.len()
    );

    let mut seen_picker_dense = HashSet::new();
    for pack in IconPackId::ALL {
        for &icon in pack.icons() {
            assert_eq!(icon.pack(), pack);
            assert!(icon.dense_index() < BuddyIconId::TOTAL_COUNT);
            assert!(seen_picker_dense.insert(icon.dense_index()));
            let wire = icon.wire_id();
            assert_eq!(BuddyIconId::parse_wire_id(&wire), Ok(icon));
        }
    }
    assert_eq!(
        seen_picker_dense.len(),
        StandardBuddy::ALL.len() + DetectedAgentKind::ALL.len()
    );

    let mut seen_atlas_dense = HashSet::new();
    for &buddy in &StandardBuddy::ALL {
        assert!(seen_atlas_dense.insert(BuddyIconId::OwOStandard(buddy).dense_index()));
    }
    for &agent in &DetectedAgentKind::ALL {
        assert!(seen_atlas_dense.insert(BuddyIconId::Agent(agent).dense_index()));
    }
    assert_eq!(seen_atlas_dense.len(), BuddyIconId::TOTAL_COUNT);

    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::OpenCli).wire_id(),
        "agent:open_cli"
    );
    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::Grok).wire_id(),
        "agent:grok"
    );
    assert_eq!(DetectedAgentKind::parse("grok"), Ok(DetectedAgentKind::Grok));
    assert_eq!(
        DetectedAgentKind::parse("grok-build"),
        Ok(DetectedAgentKind::Grok)
    );
    assert_eq!(
        classify_foreground_command("grok"),
        CommandClassification::Agent(DetectedAgentKind::Grok)
    );
    assert_eq!(
        classify_foreground_command("/opt/homebrew/bin/grok-build"),
        CommandClassification::Agent(DetectedAgentKind::Grok)
    );
    assert_eq!(
        classify_title("Grok Build — owo-mux"),
        Some(DetectedAgentKind::Grok)
    );
    assert_eq!(
        parse_footer_telemetry_and_agent(&["grok-4.3 · 18k / 1.0M · ~/repo".to_string()])
            .detected_agent,
        Some(DetectedAgentKind::Grok)
    );
    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::Kimi).wire_id(),
        "agent:kimi"
    );
    assert_eq!(DetectedAgentKind::parse("kimi"), Ok(DetectedAgentKind::Kimi));
    assert_eq!(
        DetectedAgentKind::parse("kimi-cli"),
        Ok(DetectedAgentKind::Kimi)
    );
    assert_eq!(
        classify_foreground_command("kimi"),
        CommandClassification::Agent(DetectedAgentKind::Kimi)
    );
    assert_eq!(
        classify_foreground_command("/opt/homebrew/bin/kimi-cli"),
        CommandClassification::Agent(DetectedAgentKind::Kimi)
    );
    assert_eq!(
        classify_title("Kimi CLI — owo-mux"),
        Some(DetectedAgentKind::Kimi)
    );
    assert_eq!(
        parse_footer_telemetry_and_agent(&["kimi-k2 · context: 31% · ~/repo".to_string()])
            .detected_agent,
        Some(DetectedAgentKind::Kimi)
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:opencode"),
        Ok(BuddyIconId::Agent(DetectedAgentKind::OpenCli))
    );
    assert_eq!(
        classify_foreground_command("opencode"),
        CommandClassification::Agent(DetectedAgentKind::OpenCli)
    );
    assert_eq!(
        classify_foreground_command("goose"),
        CommandClassification::Agent(DetectedAgentKind::OpenCli)
    );
    assert_eq!(
        classify_foreground_command("aider"),
        CommandClassification::Agent(DetectedAgentKind::OpenCli)
    );
    assert_eq!(
        classify_title("OpenCode — refactor sprite atlas"),
        Some(DetectedAgentKind::OpenCli)
    );

    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode).wire_id(),
        "agent:claude_code"
    );
    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity).wire_id(),
        "agent:gemini_antigravity"
    );
    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::Codex).wire_id(),
        "agent:codex"
    );
    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::Shell).wire_id(),
        "agent:shell"
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:claude"),
        Ok(BuddyIconId::Agent(DetectedAgentKind::ClaudeCode))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:agy"),
        Ok(BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:nope"),
        Err(BuddyError::UnknownIconId("agent:nope".into()))
    );

    let claude_ctx = SessionIconContext {
        title: "work",
        detected_agent: Some("claude_code"),
    };
    let legacy_alias_ctx = SessionIconContext {
        title: "work",
        detected_agent: Some("claude"),
    };
    let gemini_ctx = SessionIconContext {
        title: "work",
        detected_agent: Some("gemini_antigravity"),
    };
    let codex_ctx = SessionIconContext {
        title: "work",
        detected_agent: Some("codex"),
    };
    let empty_ctx = SessionIconContext::default();

    assert_eq!(
        IconPackId::Agent.resolve_default_icon(0, &claude_ctx),
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        IconPackId::Agent.resolve_default_icon(5, &legacy_alias_ctx),
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        IconPackId::Agent.resolve_default_icon(2, &gemini_ctx),
        BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        IconPackId::Agent.resolve_default_icon(3, &codex_ctx),
        BuddyIconId::Agent(DetectedAgentKind::Codex)
    );
    assert_eq!(
        IconPackId::Agent.resolve_default_icon(4, &empty_ctx),
        BuddyIconId::Agent(DetectedAgentKind::Shell)
    );
    Ok(())
}

#[test]
fn foreground_command_classifier_handles_agents_idle_shells_and_fallthrough_runtimes() {
    for shell in [
        "zsh",
        "-zsh",
        "/bin/zsh",
        "bash",
        "/opt/homebrew/bin/fish",
        "sh",
    ] {
        assert_eq!(
            classify_foreground_command(shell),
            CommandClassification::IdleShell,
            "expected IdleShell for {shell}"
        );
    }

    for cmd in ["claude", "/usr/local/bin/claude", "CLAUDE", "claude-code"] {
        assert_eq!(
            classify_foreground_command(cmd),
            CommandClassification::Agent(DetectedAgentKind::ClaudeCode),
            "expected ClaudeCode for {cmd}"
        );
    }

    for cmd in ["agy", "agy-cli", "antigravity", "/opt/homebrew/bin/agy"] {
        assert_eq!(
            classify_foreground_command(cmd),
            CommandClassification::Agent(DetectedAgentKind::GeminiAntigravity),
            "expected GeminiAntigravity for {cmd}"
        );
    }

    for cmd in [
        "gemini",
        "gemini-cli",
        "gemini-cli-0.1",
        "/usr/local/bin/gemini",
    ] {
        assert_eq!(
            classify_foreground_command(cmd),
            CommandClassification::Agent(DetectedAgentKind::GeminiCli),
            "expected GeminiCli for {cmd}"
        );
    }

    for cmd in [
        "codex",
        "codex-cli",
        "codex-aarch64-apple-darwin",
        "/usr/bin/codex",
    ] {
        assert_eq!(
            classify_foreground_command(cmd),
            CommandClassification::Agent(DetectedAgentKind::Codex),
            "expected Codex for {cmd}"
        );
    }

    for fallthrough in [
        "node",
        "bun",
        "deno",
        "python",
        "python3",
        "python3.12",
        "2.1.74",
        "2.1.100",
        "git",
        "cargo",
        "rustc",
        "rg",
        "vim",
    ] {
        assert_eq!(
            classify_foreground_command(fallthrough),
            CommandClassification::Fallthrough,
            "expected Fallthrough for {fallthrough}"
        );
    }
}

#[test]
fn title_classifier_detects_agent_titles_uses_earliest_match_and_rejects_false_positives() {
    assert_eq!(
        classify_title("✳ Claude Code"),
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        classify_title("⠐ Claude Code — owo-mux"),
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        classify_title("claude"),
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(
        classify_title("claude-code"),
        Some(DetectedAgentKind::ClaudeCode)
    );

    assert_eq!(
        classify_title("✦ Antigravity"),
        Some(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        classify_title("✦ Antigravity — Fix Claude icon"),
        Some(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        classify_title("Gemini CLI"),
        Some(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(
        classify_title("gemini-cli"),
        Some(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(
        classify_title("agy"),
        Some(DetectedAgentKind::GeminiAntigravity)
    );

    assert_eq!(classify_title("codex"), Some(DetectedAgentKind::Codex));
    assert_eq!(
        classify_title("OpenAI Codex — owo-mux"),
        Some(DetectedAgentKind::Codex)
    );
    assert_eq!(classify_title("codex-cli"), Some(DetectedAgentKind::Codex));

    for non_agent in [
        "3-key-claude",
        "/workspace/helper-tool",
        "cargo test — 3-key-claude",
        "vim CLAUDE.md",
        "~/.gemini/config",
        "my-codex-notes",
        "zsh",
        "cargo test",
        "",
    ] {
        assert_eq!(
            classify_title(non_agent),
            None,
            "expected no false positive for title {non_agent:?}"
        );
    }
}

#[test]
fn footer_statusline_piggyback_detects_agents_strictly_on_statusline_rows_without_prose_false_positives()
 {
    let claude_lines = vec![
        "regular output".into(),
        "Opus 4.6 (1M context) │ ctx 34% │ 2 subagents".into(),
    ];
    let claude_scan = parse_footer_telemetry_and_agent(&claude_lines);
    assert_eq!(
        claude_scan.detected_agent,
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(claude_scan.telemetry.context_used_percent, Some(34));
    assert_eq!(claude_scan.telemetry.active_subagents, Some(2));

    let sonnet_lines = vec!["Sonnet 4.6 · 12% used".into()];
    let sonnet_scan = parse_footer_telemetry_and_agent(&sonnet_lines);
    assert_eq!(
        sonnet_scan.detected_agent,
        Some(DetectedAgentKind::ClaudeCode)
    );
    assert_eq!(sonnet_scan.telemetry.context_used_percent, Some(12));

    let gemini_lines = vec!["gemini-2.5-pro │ 78% context left".into()];
    let gemini_scan = parse_footer_telemetry_and_agent(&gemini_lines);
    assert_eq!(
        gemini_scan.detected_agent,
        Some(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(gemini_scan.telemetry.context_used_percent, Some(22));

    let antigravity_bullet_lines = vec!["Antigravity • 20% used".into()];
    let antigravity_bullet = parse_footer_telemetry_and_agent(&antigravity_bullet_lines);
    assert_eq!(
        antigravity_bullet.detected_agent,
        Some(DetectedAgentKind::GeminiAntigravity)
    );

    let antigravity_opus_lines = vec!["Antigravity │ Opus 4.6 │ 22% left".into()];
    let antigravity_opus = parse_footer_telemetry_and_agent(&antigravity_opus_lines);
    assert_eq!(
        antigravity_opus.detected_agent,
        Some(DetectedAgentKind::GeminiAntigravity)
    );

    let codex_lines = vec!["gpt-5.4 high · 84% left · ~/owo-mux".into()];
    let codex_scan = parse_footer_telemetry_and_agent(&codex_lines);
    assert_eq!(codex_scan.detected_agent, Some(DetectedAgentKind::Codex));
    assert_eq!(codex_scan.telemetry.context_used_percent, Some(16));

    let o4_pipe_lines = vec!["o4-mini | 30% used".into()];
    let o4_scan = parse_footer_telemetry_and_agent(&o4_pipe_lines);
    assert_eq!(o4_scan.detected_agent, Some(DetectedAgentKind::Codex));

    for codex_o_series in [
        "o3 high · 84% left · ~/owo-mux",
        "o3-pro · 70% left · ~/owo-mux",
        "o4 · 90% left · ~/owo-mux",
    ] {
        let scan = parse_footer_telemetry_and_agent(&[codex_o_series.into()]);
        assert_eq!(
            scan.detected_agent,
            Some(DetectedAgentKind::Codex),
            "expected Codex detection for {codex_o_series:?}"
        );
    }

    // Compiler flags (`-O3`), paths (`/o3/`), and identifiers (`o3.rs`) must NOT trigger Codex.
    for non_codex in [
        "cargo build -O3 · main",
        "~/src/o3/mod.rs │ git status",
        "o4_helper.rs │ 12 lines",
    ] {
        let scan = parse_footer_telemetry_and_agent(&[non_codex.into()]);
        assert_eq!(
            scan.detected_agent, None,
            "expected no false positive for {non_codex:?}"
        );
    }

    let prose_doc_lines = vec![
        "Run claude, gemini, agy, or codex in your terminal.".into(),
        "Claude Code uses Opus 4.6 and Sonnet 4.6; Codex uses gpt-5.4.".into(),
        "Antigravity and Gemini CLI support parallel agents.".into(),
    ];
    let prose_scan = parse_footer_telemetry_and_agent(&prose_doc_lines);
    assert_eq!(prose_scan.detected_agent, None);

    let repo_statusline = vec![
        "~/Office/3-key-claude │ main".into(),
        "~/.gemini/config │ git status".into(),
    ];
    let repo_scan = parse_footer_telemetry_and_agent(&repo_statusline);
    assert_eq!(repo_scan.detected_agent, None);
}

#[test]
fn session_agent_detector_enforces_precedence_fallthrough_and_idle_shell_reset() {
    let mut detector = SessionAgentDetector::new();
    assert_eq!(detector.resolve(), DetectedAgentKind::Shell);

    detector.on_foreground_liveness(true);
    assert_eq!(
        detector.on_footer_agent(Some(DetectedAgentKind::Codex)),
        DetectedAgentKind::Codex
    );
    assert_eq!(
        detector.on_title("✳ Claude Code"),
        DetectedAgentKind::ClaudeCode
    );
    assert_eq!(
        detector.on_foreground_command(Some("agy")),
        DetectedAgentKind::GeminiAntigravity
    );

    assert_eq!(
        detector.on_foreground_command(Some("git")),
        DetectedAgentKind::GeminiAntigravity
    );
    assert_eq!(
        detector.on_foreground_command(Some("cargo")),
        DetectedAgentKind::GeminiAntigravity
    );
    assert_eq!(
        detector.on_foreground_command(Some("2.1.74")),
        DetectedAgentKind::GeminiAntigravity
    );

    assert_eq!(
        detector.on_foreground_liveness(false),
        DetectedAgentKind::Shell
    );
    assert_eq!(
        detector.on_foreground_liveness(true),
        DetectedAgentKind::Shell
    );

    assert_eq!(
        detector.on_foreground_command(Some("2.1.74")),
        DetectedAgentKind::Shell
    );
    assert_eq!(
        detector.on_title("✳ Claude Code"),
        DetectedAgentKind::ClaudeCode
    );
    assert_eq!(
        detector.on_foreground_command(Some("zsh")),
        DetectedAgentKind::Shell
    );
}

#[test]
fn runtime_live_morphs_across_agents_keeps_snoozing_icon_and_exposes_control_and_override_precedence()
-> TestResult {
    let mut runtime = build_sim_runtime()?;
    let local = HostId::new("local");
    let devbox = HostId::new("devbox");

    let s1 = runtime.spawn_local_session("local-dev".into(), None)?;
    let s2 = runtime.adopt_session(&devbox, "devbox-adopted".into(), Some("/tmp/repo".into()))?;
    let mut buddies = BuddyStateController::new();
    buddies.set_active_pack(IconPackId::Agent);

    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );
    let initial_sig = buddies.frame_signature(runtime.controller(), 0);

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("2.1.74".into()))?;
    runtime.session_backend_mut().push_output(
        s1,
        b"\x1b]2;\xe2\x9c\xb3 Claude Code\x07working...\r\n".to_vec(),
    )?;
    let outcome = runtime.pump_events_detailed_at(500)?;
    assert!(outcome.chrome_dirty);
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );
    let claude_sig = buddies.frame_signature(runtime.controller(), 0);
    assert_ne!(initial_sig, claude_sig);

    let views = buddies.project_buddies(runtime.controller(), 0);
    assert_eq!(
        views[0].icon,
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode)
    );

    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("git".into()))?;
    runtime.pump_events_detailed_at(1_500)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );
    runtime
        .session_backend_mut()
        .push_output(s1, b"\x1b]7501;state=idle\x07".to_vec())?;
    runtime.pump_events_detailed_at(6_000)?;
    let quiet_views = buddies.project_buddies(runtime.controller(), 6_000);
    assert_eq!(quiet_views[0].pose, BuddyPose::Snoozing);
    assert_eq!(
        quiet_views[0].icon,
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode)
    );

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("zsh".into()))?;
    let reset_outcome = runtime.pump_events_detailed_at(7_000)?;
    assert!(reset_outcome.chrome_dirty);
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("node".into()))?;
    runtime.session_backend_mut().push_output(
        s1,
        b"gpt-5.4 high \xc2\xb7 84% left \xc2\xb7 ~/owo-mux\r\n".to_vec(),
    )?;
    let codex_outcome = runtime.pump_events_detailed_at(8_000)?;
    assert!(codex_outcome.chrome_dirty);
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Codex)
    );

    runtime
        .session_backend_mut()
        .push_output(s1, b"\x1b]133;D;0\x07".to_vec())?;
    runtime.pump_events_detailed_at(8_100)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime
        .session_backend_mut()
        .spawn_session(owo_mux_core::SessionSpawnConfig {
            session_id: s2,
            host_id: devbox.clone(),
            title: Some("devbox-adopted".into()),
            program: None,
            args: Vec::new(),
            working_directory: Some("/tmp/repo".into()),
            initial_size: TerminalSize::new(80, 24, 8, 16)?,
            extra_env: Default::default(),
        })?;
    runtime.session_backend_mut().set_liveness(
        s2,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s2, Some("node".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(s2, Some("✦ Antigravity".into()))?;
    runtime.pump_events_detailed_at(8_100 + TELEMETRY_POLL_INTERVAL_MS)?;
    assert_eq!(
        runtime.controller().session(s2).map(|s| s.detected_agent),
        Some(DetectedAgentKind::GeminiAntigravity)
    );

    buddies.set_icon_override(s2, BuddyIconId::Agent(DetectedAgentKind::Codex));
    assert_eq!(
        buddies.project_buddies(runtime.controller(), 0)[1].icon,
        BuddyIconId::Agent(DetectedAgentKind::Codex)
    );
    buddies.set_custom_sprite(s2, 4, 4, vec![255u8; 4 * 4 * 4])?;
    assert!(
        buddies.project_buddies(runtime.controller(), 0)[1]
            .custom_sprite
            .is_some()
    );
    buddies.clear_sprite_override(s2);
    assert!(
        buddies.project_buddies(runtime.controller(), 0)[1]
            .custom_sprite
            .is_none()
    );
    assert_eq!(
        buddies.project_buddies(runtime.controller(), 0)[1].icon,
        BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity)
    );

    let status_payload = execute_get_session_status(runtime.controller(), &buddies, 0, s2)?;
    assert_eq!(
        status_payload
            .as_object()
            .and_then(|o| o.get("detected_agent"))
            .and_then(|v| v.as_str()),
        Some("gemini_antigravity")
    );

    let list_payload = execute_list_sessions(runtime.controller(), &buddies, 0, None, None);
    let listed = list_payload
        .as_object()
        .and_then(|o| o.get("sessions"))
        .and_then(|v| v.as_array())
        .ok_or("expected sessions array")?;
    assert_eq!(
        listed[0]
            .as_object()
            .and_then(|o| o.get("detected_agent"))
            .and_then(|v| v.as_str()),
        Some("shell")
    );
    assert_eq!(
        listed[1]
            .as_object()
            .and_then(|o| o.get("detected_agent"))
            .and_then(|v| v.as_str()),
        Some("gemini_antigravity")
    );

    let keep_alive_controller =
        KeepAliveController::new(SimPowerAssertion::new(PowerEnvironment {
            source: PowerSource::Ac,
            external_display_connected: false,
        }));
    let keep_alive = keep_alive_controller.summary(
        runtime.controller().hosts(),
        runtime.controller().sessions(),
    );
    let mut host_statuses = BTreeMap::new();
    host_statuses.insert(local, HostConnectionStatus::Local);
    host_statuses.insert(devbox, HostConnectionStatus::Connected);
    let wasm_panels = BTreeMap::new();
    let artifact_state = ArtifactStateSnapshot::default();
    let tickets_state = TicketsStateSnapshot {
        filter: TicketFilter::default(),
        current_repo: None,
        watched_repos: Vec::new(),
        loading: false,
        refresh_in_flight: false,
        sync_phase: TicketSyncPhase::Idle,
        sync_completed: 0,
        sync_total: 0,
        syncing_repo: None,
        last_synced_at_ms: None,
        config_error: None,
        status_error: None,
        visible_tickets: Vec::new(),
        frontier_count: 0,
        active_count: 0,
        blocked_count: 0,
        dispatch_launcher: DispatchLauncherSnapshot::default(),
    };
    let settings_state = SettingsStateSnapshot::default();
    let ui_state = UiStateSnapshot::default();
    let windows_state = WindowsStateSnapshot::default();
    let state_payload = serialize_cockpit_state(&CockpitStateSnapshot {
        controller: runtime.controller(),
        buddies: &buddies,
        now_ms: 0,
        host_statuses: &host_statuses,
        tmux_hosts_synced: true,
        theme_preset: ThemePreset::default(),
        theme_colors: ThemeColors::from_preset(ThemePreset::default()),
        settings: &settings_state,
        ui: &ui_state,
        windows: &windows_state,
        wasm_panels: &wasm_panels,
        active_wasm_panel_id: None,
        keep_alive_summary: &keep_alive,
        keep_alive_popover_open: false,
        keep_alive_error: None,
        artifact: &artifact_state,
        center_view: &owo_mux_core::CenterStageView::Terminal,
        tickets: &tickets_state,
        last_error: None,
    });
    let state_sessions = state_payload
        .as_object()
        .and_then(|o| o.get("sessions"))
        .and_then(|v| v.as_array())
        .ok_or("expected sessions array in get_state")?;
    assert_eq!(
        state_sessions[1]
            .as_object()
            .and_then(|o| o.get("detected_agent"))
            .and_then(|v| v.as_str()),
        Some("gemini_antigravity")
    );
    Ok(())
}

#[test]
fn runtime_signal0_resets_resist_stale_pane_title_lagging_liveness_dead_panes_and_post_enter_lag()
-> TestResult {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("edge-cases".into(), None)?;

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("node".into()))?;
    runtime
        .session_backend_mut()
        .set_pane_title(s1, Some("✳ Claude Code".into()))?;
    runtime.pump_events_detailed_at(500)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );

    runtime
        .session_backend_mut()
        .push_output(s1, b"\x1b]133;D;0\x07".to_vec())?;
    runtime.pump_events_detailed_at(600)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.pump_events_detailed_at(1_200)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime.pump_events_detailed_at(1_800)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: true,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("cargo".into()))?;
    runtime.pump_events_detailed_at(2_400)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime.session_backend_mut().set_liveness(
        s1,
        Some(SessionProcessLiveness {
            foreground_job_active: false,
        }),
    )?;
    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("claude".into()))?;
    runtime.pump_events_detailed_at(3_000)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );

    runtime
        .session_backend_mut()
        .set_foreground_command(s1, Some("zsh".into()))?;
    runtime.pump_events_detailed_at(3_600)?;
    runtime.set_timestamp_ms(3_700);
    runtime.send_raw_input(s1, b"claude\r")?;
    runtime
        .session_backend_mut()
        .push_output(s1, b"\x1b]2;\xe2\x9c\xb3 Claude Code\x07".to_vec())?;
    runtime.pump_events_detailed_at(4_200)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::ClaudeCode)
    );

    runtime.session_backend_mut().push_exit(s1, Some(0))?;
    let exit_outcome = runtime.pump_events_detailed_at(4_300)?;
    assert!(exit_outcome.chrome_dirty);
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.detected_agent),
        Some(DetectedAgentKind::Shell)
    );
    Ok(())
}

#[test]
fn tmux_pane_row_supports_legacy_11_col_and_new_12_col_pane_title() -> TestResult {
    let list_cmd = encode_list_panes();
    assert!(list_cmd.contains("#{pane_title}"));

    let legacy_11 = "$0\twork\t@0\tzsh\t%0\t/tmp/repo\t0\t\t\t1234\tzsh";
    let parsed_11 = parse_pane_row(legacy_11)?;
    assert_eq!(parsed_11.current_command.as_deref(), Some("zsh"));
    assert_eq!(parsed_11.pane_title, None);

    let new_12 = "$0\twork\t@0\t2.1.74\t%0\t/tmp/repo\t0\t\t\t1234\t2.1.74\t✳ Claude Code";
    let parsed_12 = parse_pane_row(new_12)?;
    assert_eq!(parsed_12.current_command.as_deref(), Some("2.1.74"));
    assert_eq!(parsed_12.pane_title.as_deref(), Some("✳ Claude Code"));

    let title_with_tab = "$0\twork\t@0\tnode\t%1\t/tmp/repo\t0\t\t\t5678\tnode\tClaude\tCode";
    let parsed_tab = parse_pane_row(title_with_tab)?;
    assert_eq!(parsed_tab.pane_title.as_deref(), Some("Claude\tCode"));
    Ok(())
}

#[test]
fn agy_and_gemini_cli_resolve_to_distinct_detected_agent_kinds() -> TestResult {
    assert_ne!(
        DetectedAgentKind::GeminiAntigravity,
        DetectedAgentKind::GeminiCli
    );
    assert_eq!(
        DetectedAgentKind::GeminiAntigravity.slug(),
        "gemini_antigravity"
    );
    assert_eq!(DetectedAgentKind::GeminiAntigravity.label(), "Antigravity");
    assert_eq!(DetectedAgentKind::GeminiCli.slug(), "gemini_cli");
    assert_eq!(DetectedAgentKind::GeminiCli.label(), "Gemini CLI");

    assert_eq!(
        DetectedAgentKind::parse("agy"),
        Ok(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        DetectedAgentKind::parse("antigravity"),
        Ok(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        DetectedAgentKind::parse("gemini_antigravity"),
        Ok(DetectedAgentKind::GeminiAntigravity)
    );
    assert_eq!(
        DetectedAgentKind::parse("gemini"),
        Ok(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(
        DetectedAgentKind::parse("gemini_cli"),
        Ok(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(
        DetectedAgentKind::parse("gemini-cli"),
        Ok(DetectedAgentKind::GeminiCli)
    );
    assert_eq!(
        DetectedAgentKind::parse("Gemini CLI"),
        Ok(DetectedAgentKind::GeminiCli)
    );

    assert_eq!(
        BuddyIconId::Agent(DetectedAgentKind::GeminiCli).wire_id(),
        "agent:gemini_cli"
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:gemini_cli"),
        Ok(BuddyIconId::Agent(DetectedAgentKind::GeminiCli))
    );
    assert_eq!(
        BuddyIconId::parse_wire_id("agent:gemini"),
        Ok(BuddyIconId::Agent(DetectedAgentKind::GeminiCli))
    );
    assert_eq!(
        IconPackId::Agent.resolve_default_icon(
            0,
            &SessionIconContext {
                title: "work",
                detected_agent: Some("gemini_cli"),
            },
        ),
        BuddyIconId::Agent(DetectedAgentKind::GeminiCli)
    );

    let agy_with_gemini_model = vec!["agy │ Gemini 2.5 Pro │ ctx 22%".into()];
    assert_eq!(
        parse_footer_telemetry_and_agent(&agy_with_gemini_model).detected_agent,
        Some(DetectedAgentKind::GeminiAntigravity)
    );
    let gemini_cli_footer = vec!["gemini │ ctx 40% │ main".into()];
    assert_eq!(
        parse_footer_telemetry_and_agent(&gemini_cli_footer).detected_agent,
        Some(DetectedAgentKind::GeminiCli)
    );
    Ok(())
}

#[test]
fn footer_detects_claude_code_from_real_harness_statusline_row() {
    let lines: Vec<String> = include_str!("fixtures/claude_code/idle_done_statusline.txt")
        .lines()
        .map(str::to_string)
        .collect();
    let scan = parse_footer_telemetry_and_agent(&lines);
    assert_eq!(scan.detected_agent, Some(DetectedAgentKind::ClaudeCode));
    assert_eq!(scan.telemetry.context_used_percent, Some(13));
    assert_eq!(scan.telemetry.active_subagents, None);
}

#[test]
fn big_five_harness_profiles_cover_session_terminal_and_interaction_contracts() {
    assert_eq!(
        BIG_FIVE_HARNESSES,
        [
            DetectedAgentKind::ClaudeCode,
            DetectedAgentKind::GeminiAntigravity,
            DetectedAgentKind::Codex,
            DetectedAgentKind::Grok,
            DetectedAgentKind::Kimi,
        ]
    );

    for kind in BIG_FIVE_HARNESSES {
        let profile = kind.harness_profile();
        assert_eq!(profile.kind, kind);
        assert!(profile.is_big_five);
        assert!(kind.is_big_five());
        // Session (left panel) baseline contract
        assert!(profile.supports_session_status);
        assert!(profile.supports_session_name);
        // Terminal (middle panel) baseline contract
        assert!(profile.supports_model);
        assert!(profile.supports_context_percent);
        assert!(profile.supports_workspace);
        assert!(profile.supports_rename_slash_command);
        // Signals baseline
        assert!(profile.supports_osc_signals);
        assert!(profile.supports_viewport_cues);
        // Terminal interaction contract
        assert_eq!(profile.scroll_behavior, HarnessScrollBehavior::StickyBottom);
        assert!(profile.bracketed_paste);
        assert_eq!(profile.file_drop_quoting, FileDropQuoting::ShellEscaped);
    }

    // Per-harness differentiation across the Big 5.
    let claude = DetectedAgentKind::ClaudeCode.harness_profile();
    assert!(claude.supports_subagents);
    assert!(claude.supports_quota_pace);
    assert!(claude.supports_lifecycle_hooks);
    assert!(claude.supports_structured_telemetry);

    let agy = DetectedAgentKind::GeminiAntigravity.harness_profile();
    assert!(agy.supports_subagents);
    assert!(agy.supports_quota_pace);
    assert!(!agy.supports_lifecycle_hooks);
    assert!(agy.supports_structured_telemetry);

    let codex = DetectedAgentKind::Codex.harness_profile();
    assert!(codex.supports_subagents);
    assert!(codex.supports_quota_pace);
    assert!(!codex.supports_lifecycle_hooks);
    assert!(codex.supports_structured_telemetry);

    let grok = DetectedAgentKind::Grok.harness_profile();
    assert!(!grok.supports_subagents);
    assert!(!grok.supports_quota_pace);
    assert!(!grok.supports_lifecycle_hooks);
    assert!(grok.supports_structured_telemetry);

    let kimi = DetectedAgentKind::Kimi.harness_profile();
    assert!(!kimi.supports_subagents);
    assert!(!kimi.supports_quota_pace);
    assert!(!kimi.supports_lifecycle_hooks);
    assert!(!kimi.supports_structured_telemetry);

    // Non-Big-5 agents and plain Shell.
    for non_big_five in [
        DetectedAgentKind::GeminiCli,
        DetectedAgentKind::OpenCli,
        DetectedAgentKind::Shell,
    ] {
        assert!(!non_big_five.is_big_five());
        assert!(!non_big_five.harness_profile().is_big_five);
        assert!(!non_big_five.harness_profile().supports_rename_slash_command);
    }
    let shell = DetectedAgentKind::Shell.harness_profile();
    assert!(!shell.supports_model);
    assert!(!shell.supports_context_percent);
    assert!(!shell.supports_quota_pace);
    assert!(!shell.supports_viewport_cues);
    assert!(shell.supports_workspace);
}
