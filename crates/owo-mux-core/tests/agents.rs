use owo_mux_core::{
    AgentProfile, AgentRegistry, BASE_SCRUBBED_PARENT_ENV_VARS, BUILTIN_AGENT_IDS, CoreError,
    DEFAULT_AGENT_FALLBACK, DEFAULT_DISPATCH_AGENT, DispatchRequest, HostId, OwoMuxConfig,
    RepoSlug, SessionTelemetry, TicketRecord, is_valid_agent_command, parse_footer_telemetry,
    parse_footer_telemetry_with_keywords, parse_mcp_config, parse_tickets_config,
    plan_worktree_dispatch_with_registry, resolve_default_agent,
};

fn sample_ticket(repo: &RepoSlug, number: u64, title: &str) -> TicketRecord {
    TicketRecord {
        id: repo.ticket_id(number),
        repository: repo.clone(),
        number,
        title: title.to_string(),
        url: format!("https://github.com/{repo}/issues/{number}"),
        body: String::new(),
        labels: Vec::new(),
        assignees: Vec::new(),
        is_open: true,
        parent_number: None,
        sub_issue_total: 0,
        sub_issue_completed: 0,
        open_blocker_count: 0,
        blocked_by_numbers: Vec::new(),
        updated_at: None,
        author: None,
        comment_count: 0,
    }
}

#[test]
fn builtin_agent_registry_ships_all_nine_validated_profiles() -> Result<(), CoreError> {
    assert_eq!(DEFAULT_AGENT_FALLBACK, "zsh");
    assert_eq!(DEFAULT_DISPATCH_AGENT, "zsh");
    assert_eq!(
        BUILTIN_AGENT_IDS,
        [
            "agy", "claude", "codex", "grok", "kimi", "opencode", "goose", "crush", "aider", "zsh"
        ]
    );

    let registry = AgentRegistry::builtin();
    let ids: Vec<&str> = registry
        .profiles()
        .iter()
        .map(|profile| profile.id.as_str())
        .collect();
    assert_eq!(ids, BUILTIN_AGENT_IDS);

    for id in BUILTIN_AGENT_IDS {
        let profile = registry
            .get(id)
            .ok_or_else(|| CoreError::backend("test", format!("missing built-in {id}")))?;
        assert_eq!(profile.id, id);
        assert_eq!(profile.command, id);
        assert!(!registry.is_custom(id));
    }

    assert_eq!(
        registry.build_invocation("agy", "Work on #155"),
        vec!["-i".to_string(), "Work on #155".to_string()]
    );
    assert_eq!(
        registry.build_invocation("claude", "Work on #155"),
        vec!["Work on #155".to_string()]
    );
    assert_eq!(
        registry.build_invocation("codex", "Work on #155"),
        vec!["Work on #155".to_string()]
    );
    assert_eq!(
        registry.build_invocation("aider", "Work on #155"),
        vec!["--message".to_string(), "Work on #155".to_string()]
    );
    assert!(registry.build_invocation("zsh", "Work on #155").is_empty());
    assert!(
        registry
            .build_invocation("opencode", "Work on #155")
            .iter()
            .any(|arg| arg == "Work on #155")
    );
    assert!(
        registry
            .build_invocation("goose", "Work on #155")
            .iter()
            .any(|arg| arg == "Work on #155")
    );
    assert!(
        registry
            .build_invocation("crush", "Work on #155")
            .iter()
            .any(|arg| arg == "Work on #155")
    );

    assert_eq!(
        registry.skip_permissions_flag("agy"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        registry.skip_permissions_flag("/opt/homebrew/bin/claude"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        registry.skip_permissions_flag("codex"),
        Some("--dangerously-bypass-approvals-and-sandbox")
    );
    assert_eq!(registry.skip_permissions_flag("opencode"), None);
    assert_eq!(registry.skip_permissions_flag("goose"), None);
    assert_eq!(registry.skip_permissions_flag("crush"), None);
    assert_eq!(registry.skip_permissions_flag("aider"), None);
    assert_eq!(registry.skip_permissions_flag("zsh"), None);

    let scrub = registry.all_scrub_env_vars();
    for base in BASE_SCRUBBED_PARENT_ENV_VARS {
        assert!(
            scrub.iter().any(|entry| entry == base),
            "missing base scrub env var {base}"
        );
    }
    assert!(scrub.iter().any(|entry| entry == "CLAUDECODE"));
    Ok(())
}

#[test]
fn custom_agent_profile_parses_overrides_dispatches_and_merges_scrub_and_telemetry()
-> Result<(), CoreError> {
    let toml_source = r#"
[tickets]
watched_repos = ["OwO-Workshop/owo-mux"]

[dispatch]
default_host = "local"
default_agent = "mybot"

[hosts.devbox]
label = "Devbox"
ssh_alias = "devbox"

[mcp]
allow_orchestrate = false

[agents.mybot]
command = "/usr/local/bin/mybot-cli"
prompt_args = [
  "--mode",
  "interactive",
  "--task={prompt}",
]
scrub_env = ["MYBOT_SESSION", "MYBOT_NESTED"]
telemetry_keywords = ["mybot", "MyBot-Pro"]

[agents.claude]
scrub_env = ["CLAUDECODE", "CLAUDE_CUSTOM_NESTED"]
"#;

    let registry = AgentRegistry::parse_toml(toml_source)?;
    assert!(registry.is_custom("mybot"));
    assert!(!registry.is_custom("claude"));

    let mybot: &AgentProfile = registry
        .get("MYBOT")
        .ok_or_else(|| CoreError::backend("test", "missing custom mybot profile"))?;
    assert_eq!(mybot.id, "mybot");
    assert_eq!(mybot.command, "/usr/local/bin/mybot-cli");
    assert_eq!(
        mybot.prompt_args,
        vec![
            "--mode".to_string(),
            "interactive".to_string(),
            "--task={prompt}".to_string(),
        ]
    );
    assert_eq!(mybot.skip_permissions_flag, None);
    assert_eq!(
        mybot.scrub_env,
        vec!["MYBOT_SESSION".to_string(), "MYBOT_NESTED".to_string()]
    );
    assert_eq!(
        mybot.telemetry_keywords,
        vec!["mybot".to_string(), "mybot-pro".to_string()]
    );

    let claude = registry
        .get("claude")
        .ok_or_else(|| CoreError::backend("test", "missing claude profile"))?;
    assert_eq!(claude.command, "claude");
    assert_eq!(claude.prompt_args, vec!["{prompt}".to_string()]);
    assert_eq!(
        claude.skip_permissions_flag.as_deref(),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        claude.scrub_env,
        vec!["CLAUDECODE".to_string(), "CLAUDE_CUSTOM_NESTED".to_string()]
    );

    let hostile_prompt = "Fix $(rm -rf /) ; `echo pwn` 'quoted'";
    assert_eq!(
        registry.build_invocation("mybot", hostile_prompt),
        vec![
            "--mode".to_string(),
            "interactive".to_string(),
            format!("--task={hostile_prompt}"),
        ]
    );
    assert_eq!(
        registry.build_invocation_with_options("mybot", hostile_prompt, true),
        vec![
            "--mode".to_string(),
            "interactive".to_string(),
            format!("--task={hostile_prompt}"),
        ]
    );

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let ticket = sample_ticket(&repo, 155, "Agent-agnostic profiles");
    let plan = plan_worktree_dispatch_with_registry(
        &DispatchRequest {
            ticket,
            repo_root: "/workspace/owo-mux".into(),
            host_id: HostId::new("local"),
            agent_command: "mybot".into(),
        },
        &registry,
        false,
    )?;
    assert_eq!(plan.agent_command, "/usr/local/bin/mybot-cli");
    assert_eq!(plan.agent_args.len(), 3);
    assert_eq!(plan.agent_args[0], "--mode");
    assert_eq!(plan.agent_args[1], "interactive");
    assert!(plan.agent_args[2].starts_with("--task=Work on "));
    assert!(plan.agent_args[2].contains("Agent-agnostic profiles"));

    let scrub = registry.all_scrub_env_vars();
    assert!(scrub.iter().any(|entry| entry == "TMUX"));
    assert!(scrub.iter().any(|entry| entry == "CLAUDECODE"));
    assert!(scrub.iter().any(|entry| entry == "CLAUDE_CUSTOM_NESTED"));
    assert!(scrub.iter().any(|entry| entry == "MYBOT_SESSION"));
    assert!(scrub.iter().any(|entry| entry == "MYBOT_NESTED"));

    let keywords = registry.all_telemetry_keywords();
    assert!(keywords.iter().any(|entry| entry == "mybot"));
    assert!(keywords.iter().any(|entry| entry == "mybot-pro"));

    let parsed_footer = parse_footer_telemetry_with_keywords(
        &["mybot-pro • 52% used • 2 agents".to_string()],
        &keywords,
    );
    assert_eq!(parsed_footer.context_used_percent, Some(52));
    assert_eq!(parsed_footer.active_subagents, Some(2));

    let tickets_cfg = parse_tickets_config(toml_source)?;
    assert_eq!(tickets_cfg.default_agent, "mybot");
    assert_eq!(tickets_cfg.configured_default_agent(), Some("mybot"));
    assert!(tickets_cfg.agents.get("mybot").is_some());

    let host_cfg = OwoMuxConfig::parse_toml(toml_source)
        .map_err(|err| CoreError::backend("host_config", err.to_string()))?;
    assert_eq!(host_cfg.hosts.len(), 1);
    assert_eq!(host_cfg.hosts[0].id, HostId::new("devbox"));

    let mcp_cfg = parse_mcp_config(toml_source)?;
    assert_eq!(mcp_cfg.allow_orchestrate, Some(false));
    Ok(())
}

#[test]
fn invalid_agent_profiles_fail_closed_with_line_numbers() -> Result<(), CoreError> {
    let cases: [(&str, &str, &str); 17] = [
        (
            "[agents.mybot]\ncommand = \"mybot\"\nunknown_key = \"oops\"\n",
            "agents.mybot.unknown_key",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"\"\n",
            "agents.mybot.command",
            "line 2",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot --flag\"\n",
            "agents.mybot.command",
            "line 2",
        ),
        (
            "[agents.mybot]\ncommand = \"-bad\"\n",
            "agents.mybot.command",
            "line 2",
        ),
        (
            "[agents.mybot]\ncommand = \"../bin/sh\"\n",
            "agents.mybot.command",
            "line 2",
        ),
        (
            "[agents.mybot]\ncommand = \"\\nmybot\\r\"\n",
            "agents.mybot.command",
            "line 2",
        ),
        (
            "[agents.mybot]\nprompt_args = [\"{prompt}\"]\n",
            "agents.mybot.command",
            "line 1",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\nskip_permissions_flag = \"--a --b\"\n",
            "agents.mybot.skip_permissions_flag",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\nskip_permissions_flag = \"\\t--yolo\\n\"\n",
            "agents.mybot.skip_permissions_flag",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\nscrub_env = [\"BAD=ENV\"]\n",
            "agents.mybot.scrub_env",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\nscrub_env = [\"\\nMY_VAR\\r\"]\n",
            "agents.mybot.scrub_env",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\nprompt_args = [\"bad\\narg\"]\n",
            "agents.mybot.prompt_args",
            "line 3",
        ),
        (
            "[agents.mybot]\ncommand = \"mybot\"\ntelemetry_keywords = [\"\\nmybot\\r\"]\n",
            "agents.mybot.telemetry_keywords",
            "line 3",
        ),
        ("[agents.]\ncommand = \"mybot\"\n", "line 1", "line 1"),
        ("[agents.-bad]\ncommand = \"mybot\"\n", "line 1", "line 1"),
        ("[[agents.mybot]\ncommand = \"mybot\"\n", "line 1", "line 1"),
        (
            "[agents.mybot]\ncommand = \"a\"\n[agents.mybot]\ncommand = \"b\"\n",
            "agents.mybot",
            "line 3",
        ),
    ];

    for (toml_source, expected_key, expected_line_hint) in cases {
        let err = AgentRegistry::parse_toml(toml_source);
        let Err(CoreError::InvalidConfig { key, message }) = err else {
            return Err(CoreError::backend(
                "test",
                format!("expected InvalidConfig for TOML:\n{toml_source}\ngot: {err:?}"),
            ));
        };
        assert_eq!(
            key, expected_key,
            "unexpected error key for TOML:\n{toml_source}\nmessage={message}"
        );
        assert!(
            message.contains(expected_line_hint) || key.contains(expected_line_hint),
            "expected line reference `{expected_line_hint}` in key=`{key}` message=`{message}` for TOML:\n{toml_source}"
        );
        assert!(
            parse_tickets_config(toml_source).is_err(),
            "parse_tickets_config must also fail loudly on invalid [agents.*]:\n{toml_source}"
        );
    }
    Ok(())
}

#[test]
fn resolve_default_agent_prefers_configured_then_first_installed_builtin_then_zsh() {
    assert_eq!(
        resolve_default_agent(Some("mybot"), &["claude", "codex"]),
        "mybot"
    );
    assert_eq!(resolve_default_agent(Some("  aider  "), &["agy"]), "aider");
    assert_eq!(resolve_default_agent(None, &["codex", "claude"]), "claude");
    assert_eq!(
        resolve_default_agent(None, &["/opt/homebrew/bin/opencode"]),
        "opencode"
    );
    assert_eq!(
        resolve_default_agent(Some("   "), &["goose", "aider"]),
        "goose"
    );
    assert_eq!(resolve_default_agent(None, &["crush"]), "crush");
    assert_eq!(resolve_default_agent(None, &["aider"]), "aider");
    assert_eq!(resolve_default_agent(None, &["zsh"]), "zsh");
    assert_eq!(resolve_default_agent(None, &[]), "zsh");
    assert_eq!(resolve_default_agent(None, &["unknown-tool"]), "zsh");
}

#[test]
fn telemetry_recognizes_all_builtin_open_cli_agents_without_extra_config() {
    for line in [
        "opencode • 34% used • 1 agent",
        "goose | 61% left | 2 agents",
        "crush • 22% used • 3 agents",
        "aider | 45% used | 1 agent",
    ] {
        let parsed = parse_footer_telemetry(&[line.to_string()]);
        assert!(
            parsed.context_used_percent.is_some(),
            "expected context % parsed for `{line}`"
        );
        assert!(
            parsed.active_subagents.is_some(),
            "expected subagent count parsed for `{line}`"
        );
    }

    assert_eq!(
        parse_footer_telemetry_with_keywords(&["foo | 50% used".to_string()], &[String::new()]),
        SessionTelemetry::default()
    );
}

#[test]
fn skip_permissions_flag_preserves_custom_profile_identity_and_fail_closed_opt_out()
-> Result<(), CoreError> {
    assert!(!is_valid_agent_command("../sh"));
    assert!(!is_valid_agent_command("/usr/local/../bin/sh"));
    assert!(!is_valid_agent_command(".."));

    let toml_source = r#"
[foreign]
nested = [
  ["a", "b"],
]

[agents . claude-safe]
command = "claude"
skip_permissions_flag = ""

["agents".yolo-bot]
command = "mybot"
skip_permissions_flag = "--yolo"

[agents.codex]
skip_permissions_flag = ""
"#;

    let registry = AgentRegistry::parse_toml(toml_source)?;
    assert_eq!(registry.skip_permissions_flag("claude-safe"), None);
    assert_eq!(registry.skip_permissions_flag("yolo-bot"), Some("--yolo"));
    assert_eq!(registry.skip_permissions_flag("codex"), None);

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let ticket = sample_ticket(&repo, 155, "Safe claude alias");
    let plan = plan_worktree_dispatch_with_registry(
        &DispatchRequest {
            ticket,
            repo_root: "/workspace/owo-mux".into(),
            host_id: HostId::new("local"),
            agent_command: "claude-safe".into(),
        },
        &registry,
        false,
    )?;
    assert_eq!(plan.agent_profile, "claude-safe");
    assert_eq!(plan.agent_command, "claude");

    let applied_args =
        registry.apply_skip_permissions_flag(&plan.agent_profile, plan.agent_args.clone(), true);
    assert!(
        !applied_args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"),
        "custom claude-safe profile with empty skip_permissions_flag must not inherit built-in claude flag"
    );

    let yolo_args = registry.build_invocation_with_options("yolo-bot", "fix bug", true);
    assert_eq!(yolo_args, vec!["--yolo".to_string(), "fix bug".to_string()]);
    Ok(())
}

/// Claude rejects `--session-id` next to `--resume`/`--continue`, and a caller's own id wins.
#[test]
fn claude_launches_bind_a_per_pane_session_id_unless_the_caller_picks_one() -> Result<(), CoreError>
{
    let registry = AgentRegistry::builtin();
    let id = "0f1e2d3c-4b5a-4978-8695-a4b3c2d1e0f9";
    let bound = registry.apply_session_id_flag("claude", vec!["fix it".into()], id);
    assert_eq!(
        bound,
        vec!["--session-id".to_string(), id.into(), "fix it".into()]
    );
    let bound_path = registry.apply_session_id_flag("/opt/homebrew/bin/claude", Vec::new(), id);
    assert_eq!(bound_path, vec!["--session-id".to_string(), id.into()]);

    for own in [
        vec!["--session-id".to_string(), "abc".into()],
        vec!["--session-id=abc".to_string()],
        vec!["--resume".to_string()],
        vec!["-r".to_string(), "abc".into()],
        vec!["--resume=abc".to_string()],
        vec!["--continue".to_string()],
        vec!["-c".to_string()],
        vec!["--from-pr".to_string(), "12".into()],
        vec!["--teleport".to_string()],
        vec!["mcp".to_string(), "list".into()],
        vec!["update".to_string()],
    ] {
        assert_eq!(
            registry.apply_session_id_flag("claude", own.clone(), id),
            own
        );
    }
    for agent in ["agy", "codex", "gemini", "zsh", "mybot"] {
        assert_eq!(
            registry.apply_session_id_flag(agent, Vec::new(), id),
            Vec::<String>::new(),
            "{agent} must not get --session-id"
        );
    }

    let custom = AgentRegistry::parse_toml(
        "[agents.claude-safe]\ncommand = \"claude\"\n\n[agents.claude]\ncommand = \"my-wrapper\"\n",
    )?;
    for agent in ["claude-safe", "claude"] {
        assert_eq!(
            custom.apply_session_id_flag(agent, Vec::new(), id),
            Vec::<String>::new(),
            "{agent} must not be bound"
        );
    }
    Ok(())
}

#[test]
fn formats_random_bytes_as_a_v4_session_uuid() {
    use owo_mux_core::format_uuid_v4;
    assert_eq!(
        format_uuid_v4([0xff; 16]),
        "ffffffff-ffff-4fff-bfff-ffffffffffff"
    );
    assert_eq!(
        format_uuid_v4([0; 16]),
        "00000000-0000-4000-8000-000000000000"
    );
}

#[test]
fn grok_builtin_profile_and_status_line_overlay_respect_existing_config() -> Result<(), CoreError> {
    use std::io;
    use std::path::Path;
    use owo_mux_core::{GROK_STATUS_LINE_CONFIG_OVERLAY, grok_status_line_config_overlay};

    let registry = AgentRegistry::builtin();
    let grok = registry
        .get("grok")
        .ok_or_else(|| CoreError::backend("test", "missing built-in grok profile"))?;
    assert_eq!(grok.command, "grok");
    assert_eq!(grok.skip_permissions_flag.as_deref(), Some("--yolo"));
    assert_eq!(
        grok.telemetry_keywords,
        vec!["grok".to_string(), "grok-build".to_string()]
    );
    assert_eq!(
        registry.build_invocation("grok", "Fix #486"),
        vec!["Fix #486".to_string()]
    );

    let home = Path::new("/Users/example");
    let not_found = |_p: &Path| Err(io::Error::new(io::ErrorKind::NotFound, "missing"));
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, not_found),
        Some(GROK_STATUS_LINE_CONFIG_OVERLAY)
    );
    assert_eq!(
        grok_status_line_config_overlay(
            Some(r#"{"ui":{}}"#),
            None,
            home,
            None,
            not_found
        ),
        None,
        "preset GROK_CONFIG must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(
            None,
            Some("/tmp/custom.json"),
            home,
            None,
            not_found
        ),
        None,
        "preset GROK_CONFIG_PATH must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Ok("[ui]\ntheme = \"dark\"\n".to_string())
        }),
        Some(GROK_STATUS_LINE_CONFIG_OVERLAY)
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Ok("[ui.status_line]\ntype = \"disabled\"\n".to_string())
        }),
        None,
        "explicit [ui.status_line] table must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Ok("[ui]\nstatus_line = { type = \"command\", command = \"~/s.sh\" }\n".to_string())
        }),
        None,
        "inline [ui] status_line key must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Ok("[ui]\nstatus_line.type = \"disabled\"\n".to_string())
        }),
        None,
        "dotted [ui] status_line.* key must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Ok("ui.status_line.type = \"disabled\"\n".to_string())
        }),
        None,
        "top-level dotted ui.status_line.* key must not be overwritten"
    );
    assert_eq!(
        grok_status_line_config_overlay(None, None, home, None, |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        }),
        None,
        "unreadable config.toml must fail closed without overwriting"
    );
    Ok(())
}

#[test]
fn kimi_builtin_profile_supports_dispatch_and_telemetry_keywords() -> Result<(), CoreError> {
    let registry = AgentRegistry::builtin();
    let kimi = registry
        .get("kimi")
        .ok_or_else(|| CoreError::backend("test", "missing built-in kimi profile"))?;
    assert_eq!(kimi.command, "kimi");
    assert_eq!(kimi.skip_permissions_flag.as_deref(), Some("--yolo"));
    assert_eq!(
        kimi.telemetry_keywords,
        vec![
            "kimi".to_string(),
            "kimi-cli".to_string(),
            "kimi-".to_string()
        ]
    );
    assert_eq!(
        registry.build_invocation("kimi", "Fix #519"),
        vec!["--prompt".to_string(), "Fix #519".to_string()]
    );
    assert_eq!(
        registry.build_invocation_with_options("kimi", "Fix #519", true),
        vec![
            "--yolo".to_string(),
            "--prompt".to_string(),
            "Fix #519".to_string()
        ]
    );
    Ok(())
}
