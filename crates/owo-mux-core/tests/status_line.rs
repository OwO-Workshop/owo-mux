use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use owo_mux_core::{AgentRegistry, CoreError, parse_footer_telemetry};

const HOME: &str = "/Users/tester";
const CWD: &str = "/work/repo";
const SCRIPT: &str = "/Users/tester/context/harness/tools/statusline/statusline.py";

/// In-memory settings files keyed by absolute path; anything else reads as `NotFound`.
fn fake_fs(files: &[(&str, &str)]) -> impl Fn(&Path) -> io::Result<String> {
    let map: BTreeMap<PathBuf, String> = files
        .iter()
        .map(|(path, body)| (PathBuf::from(path), (*body).to_string()))
        .collect();
    move |path: &Path| {
        map.get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

fn apply(agent: &str, args: Vec<String>, files: &[(&str, &str)]) -> Vec<String> {
    AgentRegistry::builtin().apply_status_line_settings(
        agent,
        args,
        Path::new(SCRIPT),
        Path::new(HOME),
        Some(Path::new(CWD)),
        fake_fs(files),
    )
}

fn expected_settings_arg() -> String {
    format!(r#"{{"statusLine":{{"command":"'{SCRIPT}'","type":"command"}}}}"#)
}

#[test]
fn injects_harness_statusline_when_no_settings_declare_one() {
    let args = apply("claude", vec!["fix it".into()], &[]);
    assert_eq!(
        args,
        vec![
            "--settings".to_string(),
            expected_settings_arg(),
            "fix it".into()
        ]
    );

    let agy = apply(
        "/Users/tester/.local/bin/agy",
        Vec::new(),
        &[(
            "/Users/tester/.gemini/antigravity-cli/settings.json",
            r#"{"statusLine":{"type":"","command":""},"verbosity":"low"}"#,
        )],
    );
    assert_eq!(agy, vec!["--settings".to_string(), expected_settings_arg()]);
}

#[test]
fn never_overrides_an_existing_statusline_in_any_scope() {
    let existing = r#"{"statusLine":{"type":"command","command":"~/my-line.sh"}}"#;
    for path in [
        "/Users/tester/.claude/settings.json",
        "/work/repo/.claude/settings.json",
        "/work/repo/.claude/settings.local.json",
    ] {
        assert_eq!(
            apply("claude", Vec::new(), &[(path, existing)]),
            Vec::<String>::new(),
            "statusLine in {path} must win"
        );
    }
    assert_eq!(
        apply(
            "agy",
            Vec::new(),
            &[(
                "/Users/tester/.gemini/antigravity-cli/settings.json",
                existing
            )]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn skips_injection_when_settings_are_unreadable_or_flag_already_present() {
    assert_eq!(
        apply(
            "claude",
            Vec::new(),
            &[("/Users/tester/.claude/settings.json", "{not json")]
        ),
        Vec::<String>::new()
    );

    assert_eq!(
        apply(
            "claude",
            Vec::new(),
            &[("/work/repo/.claude/settings.local.json", "[]")]
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        apply(
            "claude",
            Vec::new(),
            &[(
                "/work/repo/.claude/settings.json",
                r#"{"statusLine":{"type":"command","command":"  "}}"#
            )]
        )
        .len(),
        2,
        "a blank statusLine.command counts as none"
    );

    let denied = AgentRegistry::builtin().apply_status_line_settings(
        "claude",
        Vec::new(),
        Path::new(SCRIPT),
        Path::new(HOME),
        Some(Path::new(CWD)),
        |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
    );
    assert_eq!(denied, Vec::<String>::new());

    let own = vec!["--settings".to_string(), "/tmp/mine.json".into()];
    assert_eq!(apply("claude", own.clone(), &[]), own);
    let own_eq = vec!["--settings=/tmp/mine.json".to_string()];
    assert_eq!(apply("claude", own_eq.clone(), &[]), own_eq);
}

#[test]
fn leaves_other_agents_untouched() {
    for agent in ["codex", "zsh", "opencode", "/usr/bin/aider", "mybot"] {
        assert_eq!(apply(agent, vec!["x".into()], &[]), vec!["x".to_string()]);
    }
}

#[test]
fn custom_profiles_and_replaced_commands_never_get_an_injected_statusline() -> Result<(), CoreError>
{
    let registry = AgentRegistry::parse_toml(
        "[agents.claude-safe]\ncommand = \"claude\"\n\n[agents.claude]\ncommand = \"my-wrapper\"\n",
    )?;
    for agent in ["claude-safe", "claude"] {
        let args = registry.apply_status_line_settings(
            agent,
            Vec::new(),
            Path::new(SCRIPT),
            Path::new(HOME),
            None,
            fake_fs(&[]),
        );
        assert_eq!(args, Vec::<String>::new(), "{agent} must not be hooked");
    }
    let skip_only = AgentRegistry::parse_toml("[agents.claude]\nskip_permissions_flag = \"\"\n")?;
    let args = skip_only.apply_status_line_settings(
        "claude",
        Vec::new(),
        Path::new(SCRIPT),
        Path::new(HOME),
        None,
        fake_fs(&[]),
    );
    assert_eq!(
        args.len(),
        2,
        "overrides that keep the command keep the hook"
    );
    Ok(())
}

#[test]
fn footer_scrape_reads_ctx_from_the_harness_statusline() {
    let claude = "Opus 5.5·high │ ctx 27% 268k │ 5h 32% ⟳3h36m │ 7d 5% ⟳6d8h │ pace +4%";
    assert_eq!(
        parse_footer_telemetry(&[claude.to_string()]).context_used_percent,
        Some(27)
    );
    let agy = "Gemini 4 Neon (High) │ ctx 41% 12k │ plan n/a";
    assert_eq!(
        parse_footer_telemetry(&[agy.to_string()]).context_used_percent,
        Some(41)
    );
}
