use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use owo_mux_app::{
    CommandOutput, DEFAULT_TERM_PROGRAM, GhCommandRunner, GhTicketSource,
    LEGACY_SETUP_HOOK_DEPRECATION_WARNING, SystemGhRunner, build_dispatch_spawn_command,
    build_remote_git_probe_command, build_remote_git_probe_ssh_args, build_remote_worktree_script,
    classify_remote_git_probe_output, decode_working_directory_path, discover_git_repo_from_dir,
    load_tickets_config_from_path, load_tickets_config_from_paths, parse_gh_issue_json,
    parse_gh_issues_json, prepare_worktree_for_host, resolve_worktree_setup_hook,
    shell_single_quote,
};
use owo_mux_core::{
    CoreError, DispatchRequest, Host, HostId, LEGACY_CONFIG_DEPRECATION_WARNING,
    LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH, RemoteHostConfig, RepoSlug, TicketSource,
    WORKTREE_SETUP_HOOK_RELATIVE_PATH, command_control_socket_path_checked, plan_worktree_dispatch,
};

/// Polls an immediately-ready `GhTicketSource` fixture future without spawning an async runtime.
fn block_on_ready<T, F: Future<Output = Result<T, CoreError>>>(future: F) -> Result<T, CoreError> {
    let mut cx = Context::from_waker(Waker::noop());
    let mut pinned = Box::pin(future);
    match Pin::as_mut(&mut pinned).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => Err(CoreError::backend(
            "block_on_ready",
            "expected GhTicketSource future to complete immediately with fixture runner",
        )),
    }
}

type RecordedCall = (Vec<String>, Option<String>);

/// Deterministic `GhCommandRunner` test double replaying queued outputs and recording every `(args, stdin)` call.
struct FixtureGhRunner {
    responses: Mutex<Vec<Result<CommandOutput, CoreError>>>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl FixtureGhRunner {
    /// Constructs a runner that pops fixture outputs in FIFO order.
    fn with_outputs(outputs: Vec<Result<CommandOutput, CoreError>>) -> Self {
        Self {
            responses: Mutex::new(outputs),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Returns a cloned snapshot of all `(args, stdin)` invocations recorded so far.
    fn recorded_calls(&self) -> Result<Vec<RecordedCall>, CoreError> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| CoreError::backend("fixture runner", "mutex poisoned"))
    }
}

impl GhCommandRunner for FixtureGhRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<CommandOutput, CoreError> {
        let mut calls = self
            .calls
            .lock()
            .map_err(|_| CoreError::backend("fixture runner", "mutex poisoned"))?;
        calls.push((args.to_vec(), stdin.map(ToString::to_string)));
        drop(calls);

        let mut responses = self
            .responses
            .lock()
            .map_err(|_| CoreError::backend("fixture runner", "mutex poisoned"))?;
        if responses.is_empty() {
            return Err(CoreError::backend(
                "fixture runner",
                "no queued fixture response",
            ));
        }
        responses.remove(0)
    }
}

/// Multi-page `gh api --paginate --slurp` fixture covering UTF-16 surrogates, PR filtering, duplicates, and blockers.
const GH_SLURPED_ISSUES_FIXTURE: &str = r#"[
  [
    {
      "number": 15,
      "title": "Build: Tickets Panel & Dispatch \uD83D\uDE80",
      "state": "open",
      "html_url": "https://github.com/owo-workshop/owo-mux/issues/15",
      "body": "Part of #10\nDetails with \"quotes\" and \\backslash.",
      "updated_at": "2026-12-02T17:15:30Z",
      "user": {"login": "constdecimalserrno"},
      "comments": 7,
      "labels": [{"name": "ready-for-agent"}, {"name": "runbook:03-implement"}],
      "assignees": [{"login": "constdecimalserrno"}],
      "parent_issue_url": "https://api.github.com/repos/owo-workshop/owo-mux/issues/10",
      "sub_issues_summary": {"total": 4, "completed": 1, "percent_completed": 25},
      "issue_dependencies_summary": {"blocked_by": 0, "total_blocked_by": 0, "blocking": 1, "total_blocking": 1}
    },
    {
      "number": 18,
      "title": "Build: MCP server",
      "state": "open",
      "html_url": "https://github.com/owo-workshop/owo-mux/issues/18",
      "body": "Blocked by: #12, #15",
      "updated_at": "   ",
      "user": null,
      "comments": 0,
      "labels": [{"name": "ready-for-agent"}],
      "assignees": [],
      "parent_issue_url": null,
      "sub_issues_summary": {"total": 0, "completed": 0, "percent_completed": 0},
      "issue_dependencies_summary": {"blocked_by": 4, "total_blocked_by": 4, "blocking": 0, "total_blocking": 0}
    },
    {
      "number": 19,
      "title": "PR: Runnable GPUI shell",
      "state": "open",
      "html_url": "https://github.com/owo-workshop/owo-mux/pull/19",
      "body": "Pull request that must be filtered out",
      "labels": [],
      "assignees": [],
      "pull_request": {"url": "https://api.github.com/repos/owo-workshop/owo-mux/pulls/19"}
    }
  ],
  [
    {
      "number": 15,
      "title": "Duplicate across offset pages",
      "state": "open",
      "html_url": "https://github.com/owo-workshop/owo-mux/issues/15"
    }
  ]
]"#;

#[test]
fn gh_issues_json_parser_handles_slurp_dedup_surrogates_and_rejects_invalid_json()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let tickets = parse_gh_issues_json(&repo, GH_SLURPED_ISSUES_FIXTURE)?;

    assert_eq!(tickets.len(), 2);

    let t15 = &tickets[0];
    assert_eq!(t15.number, 15);
    assert_eq!(t15.title, "Build: Tickets Panel & Dispatch 🚀");
    assert_eq!(t15.parent_number, Some(10));
    assert_eq!(t15.sub_issue_total, 4);
    assert_eq!(t15.sub_issue_completed, 1);
    assert_eq!(t15.open_blocker_count, 0);
    assert!(t15.is_ready_for_agent());
    assert_eq!(t15.assignees, vec!["constdecimalserrno".to_string()]);
    assert_eq!(t15.updated_at.as_deref(), Some("2026-12-02T17:15:30Z"));
    assert_eq!(t15.author.as_deref(), Some("constdecimalserrno"));
    assert_eq!(t15.comment_count, 7);
    assert!(t15.body.contains("\"quotes\""));

    let t18 = &tickets[1];
    assert_eq!(t18.number, 18);
    assert_eq!(t18.open_blocker_count, 4);
    assert_eq!(t18.blocked_by_numbers, vec![12, 15]);
    assert_eq!(t18.parent_number, None);
    assert_eq!(t18.updated_at, None);
    assert_eq!(t18.author, None);
    assert_eq!(t18.comment_count, 0);

    for bad_json in [
        "",
        "{not valid json",
        r#"[{"number": 01, "title": "bad zero"}]"#,
        r#"[{"number": 1, "title": "\u+041"}]"#,
    ] {
        assert!(
            matches!(
                parse_gh_issues_json(&repo, bad_json),
                Err(CoreError::BackendFailure { .. })
            ),
            "expected JSON parse error for {bad_json:?}"
        );
    }

    let single_pr = parse_gh_issue_json(
        &repo,
        r#"{"number":19,"title":"PR","state":"open","html_url":"https://github.com/a/b/pull/19","pull_request":{"url":"x"}}"#,
    )?;
    assert_eq!(single_pr, None);
    Ok(())
}

#[test]
fn gh_ticket_source_handles_list_get_strict_404_errors_claim_and_comment() -> Result<(), CoreError>
{
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let runner = FixtureGhRunner::with_outputs(vec![
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
            stderr: String::new(),
        }),
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Not Found (HTTP 404)".to_string(),
        }),
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Internal Server Error (HTTP 500) on repos/owo-workshop/owo-mux/issues/404"
                .to_string(),
        }),
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        }),
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        }),
    ]);

    let source = GhTicketSource::with_runner(runner);

    let open = block_on_ready(source.list_open(&repo))?;
    assert_eq!(open.len(), 2);

    assert_eq!(block_on_ready(source.get(&repo, 404))?, None);

    assert!(matches!(
        block_on_ready(source.get(&repo, 404)),
        Err(CoreError::BackendFailure { context, .. }) if context.contains("404")
    ));

    assert!(matches!(
        block_on_ready(source.get(&repo, 0)),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "issue_number"
    ));
    assert!(matches!(
        block_on_ready(source.comment(&repo, 15, "   ")),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "comment_body"
    ));

    block_on_ready(source.claim(&repo, 15))?;
    block_on_ready(source.comment(&repo, 15, "Dispatched worktree session"))?;

    let calls = source.runner().recorded_calls()?;
    assert_eq!(calls.len(), 5);
    assert!(
        calls[0]
            .0
            .iter()
            .any(|arg| arg.contains("issues?state=open"))
    );
    assert_eq!(
        calls[3].0,
        vec![
            "issue",
            "edit",
            "15",
            "--repo",
            "owo-workshop/owo-mux",
            "--add-assignee",
            "@me"
        ]
    );
    assert_eq!(
        calls[4].0,
        vec![
            "issue",
            "comment",
            "15",
            "--repo",
            "owo-workshop/owo-mux",
            "--body-file",
            "-"
        ]
    );
    assert_eq!(calls[4].1.as_deref(), Some("Dispatched worktree session"));
    Ok(())
}

#[test]
fn load_tickets_config_from_path_returns_defaults_when_missing_and_errors_when_invalid()
-> Result<(), CoreError> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let missing_path = std::env::temp_dir().join(format!("cb-missing-config-{unique}.toml"));
    let defaults = load_tickets_config_from_path(&missing_path)?;
    assert_eq!(defaults.default_host, HostId::new("local"));
    assert_eq!(defaults.default_agent, "zsh");
    assert_eq!(defaults.configured_default_agent(), None);

    let custom_agent_path =
        std::env::temp_dir().join(format!("cb-custom-agent-config-{unique}.toml"));
    fs::write(
        &custom_agent_path,
        "[dispatch]\ndefault_agent = \"mybot\"\n\n[agents.mybot]\ncommand = \"/usr/local/bin/mybot\"\nprompt_args = [\"--prompt\", \"{prompt}\"]\nscrub_env = [\"MYBOT_NESTED\"]\ntelemetry_keywords = [\"mybot\"]\n",
    )
    .map_err(|err| CoreError::backend("write custom agent config", err.to_string()))?;
    let loaded_custom = load_tickets_config_from_path(&custom_agent_path)?;
    let _ = fs::remove_file(&custom_agent_path);
    assert_eq!(loaded_custom.default_agent, "mybot");
    assert_eq!(loaded_custom.configured_default_agent(), Some("mybot"));
    assert_eq!(
        loaded_custom
            .agents
            .get("mybot")
            .map(|profile| profile.command.as_str()),
        Some("/usr/local/bin/mybot")
    );

    let bad_path = std::env::temp_dir().join(format!("cb-bad-config-{unique}.toml"));
    fs::write(&bad_path, "[tickets\nwatched_repos = []\n")
        .map_err(|err| CoreError::backend("write temp config", err.to_string()))?;
    let err = load_tickets_config_from_path(&bad_path);
    let _ = fs::remove_file(&bad_path);
    assert!(matches!(
        err,
        Err(CoreError::InvalidConfig { key, .. }) if key == "line 1"
    ));
    Ok(())
}

fn init_temp_git_repo(
    repo_dir: &Path,
    setup_script_contents: Option<&str>,
) -> Result<(), CoreError> {
    fs::create_dir_all(repo_dir)
        .map_err(|err| CoreError::backend("create temp repo", err.to_string()))?;

    let run_git = |args: &[&str]| -> Result<(), CoreError> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(args)
            .output()
            .map_err(|err| CoreError::backend("git test setup", err.to_string()))?;
        if !output.status.success() {
            return Err(CoreError::backend(
                "git test setup",
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }
        Ok(())
    };

    run_git(&["init", "-b", "main"])?;
    run_git(&["config", "user.email", "test@owo-mux.local"])?;
    run_git(&["config", "user.name", "OwO Mux Test"])?;
    run_git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:constdecimalserrno/demo-repo.git",
    ])?;

    fs::write(repo_dir.join("README.md"), "# demo\n")
        .map_err(|err| CoreError::backend("write readme", err.to_string()))?;

    if let Some(script) = setup_script_contents {
        let setup_dir = repo_dir.join(".owo-mux");
        fs::create_dir_all(&setup_dir)
            .map_err(|err| CoreError::backend("create setup dir", err.to_string()))?;
        fs::write(setup_dir.join("setup.sh"), script)
            .map_err(|err| CoreError::backend("write setup.sh", err.to_string()))?;
    }

    run_git(&["add", "."])?;
    run_git(&["commit", "-m", "initial commit"])?;
    Ok(())
}

#[test]
fn worktree_dispatch_handles_setup_hook_duplicate_rollback_osc7_and_spawn_commands()
-> Result<(), CoreError> {
    assert_eq!(shell_single_quote("it's safe"), "'it'\\''s safe'");
    assert_eq!(
        decode_working_directory_path("file://laptop.local/home/user/my%20repo"),
        Some("/home/user/my repo".to_string())
    );
    assert_eq!(
        decode_working_directory_path("/workspace/owo-mux"),
        Some("/workspace/owo-mux".to_string())
    );

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sandbox_root = std::env::temp_dir().join(format!("owo-mux-wt-test-{unique}"));
    let repo_dir = sandbox_root.join("demo-repo");
    init_temp_git_repo(
        &repo_dir,
        Some("#!/bin/sh\necho SETUP_RAN > .setup-marker\n"),
    )?;

    let repo_dir_str = repo_dir.to_string_lossy().into_owned();
    let osc7_uri = format!("file://localhost{repo_dir_str}");
    let discovered = discover_git_repo_from_dir(&osc7_uri);
    assert_eq!(
        discovered.as_ref().map(|(slug, _)| slug.full_name()),
        Some("constdecimalserrno/demo-repo".to_string())
    );

    let repo = RepoSlug::parse("constdecimalserrno/demo-repo")?;
    let tickets = parse_gh_issues_json(&repo, GH_SLURPED_ISSUES_FIXTURE)?;
    let local_host = Host::local(HostId::new("local"), "Local");
    let plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: repo_dir_str.clone(),
        host_id: local_host.id.clone(),
        agent_command: "agy".into(),
    })?;

    let prepared = prepare_worktree_for_host(&plan, &local_host)?;
    assert_eq!(prepared.worktree_path, plan.worktree_path);
    assert!(prepared.setup_hook_ran);

    let marker_path = Path::new(&plan.worktree_path).join(".setup-marker");
    let marker_content = fs::read_to_string(&marker_path)
        .map_err(|err| CoreError::backend("read setup marker", err.to_string()))?;
    assert_eq!(marker_content.trim(), "SETUP_RAN");

    let canonical_repo = fs::canonicalize(&repo_dir)
        .map_err(|err| CoreError::backend("canonicalize repo", err.to_string()))?;
    let discovered_from_wt = discover_git_repo_from_dir(&plan.worktree_path);
    assert_eq!(
        discovered_from_wt
            .as_ref()
            .and_then(|(_, root)| fs::canonicalize(root).ok()),
        Some(canonical_repo)
    );

    assert!(matches!(
        prepare_worktree_for_host(&plan, &local_host),
        Err(CoreError::BackendFailure { context, .. }) if context == "git worktree add"
    ));

    let failing_repo = sandbox_root.join("failing-repo");
    init_temp_git_repo(
        &failing_repo,
        Some("#!/bin/sh\necho hook boom >&2\nexit 1\n"),
    )?;
    let failing_plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: failing_repo.to_string_lossy().into_owned(),
        host_id: local_host.id.clone(),
        agent_command: "agy".into(),
    })?;
    assert!(matches!(
        prepare_worktree_for_host(&failing_plan, &local_host),
        Err(CoreError::BackendFailure { context, .. }) if context == "run .owo-mux/setup.sh"
    ));
    assert!(!Path::new(&failing_plan.worktree_path).exists());

    let plain_repo = sandbox_root.join("plain-repo");
    init_temp_git_repo(&plain_repo, None)?;
    let plain_plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: plain_repo.to_string_lossy().into_owned(),
        host_id: local_host.id.clone(),
        agent_command: "bash".into(),
    })?;
    let plain_prepared = prepare_worktree_for_host(&plain_plan, &local_host)?;
    assert!(!plain_prepared.setup_hook_ran);

    let local_spawn = build_dispatch_spawn_command(&plan, &local_host, "/bin/zsh");
    assert_eq!(local_spawn.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(
        local_spawn.working_directory.as_deref(),
        Some(plan.worktree_path.as_str())
    );
    assert!(local_spawn.args.iter().any(|arg| arg.contains("agy")));
    assert!(local_spawn.args.iter().any(|arg| arg.contains("-i")));

    let bash_spawn = build_dispatch_spawn_command(&plain_plan, &local_host, "/bin/zsh");
    assert_eq!(bash_spawn.program.as_deref(), Some("bash"));

    let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");
    let remote_spawn = build_dispatch_spawn_command(&plan, &remote_host, "/bin/zsh");
    assert_eq!(remote_spawn.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(remote_spawn.args[0], "-l");
    assert_eq!(remote_spawn.args[1], "-c");
    assert!(remote_spawn.args[2].contains("agy"));
    assert_eq!(
        remote_spawn.working_directory.as_deref(),
        Some(plan.worktree_path.as_str())
    );

    let remote_script = build_remote_worktree_script(&plan);
    assert!(remote_script.contains("[ -d "));
    assert!(remote_script.contains("worktree remove --force"));
    assert!(remote_script.contains("branch -D"));

    let custom_empty_registry = owo_mux_core::AgentRegistry::parse_toml(
        r#"
[agents.mybot]
command = "mybot"
prompt_args = []
"#,
    )?;
    let custom_empty_plan = owo_mux_core::plan_worktree_dispatch_with_registry(
        &DispatchRequest {
            ticket: tickets[0].clone(),
            repo_root: plain_repo.to_string_lossy().into_owned(),
            host_id: HostId::new("local"),
            agent_command: "mybot".into(),
        },
        &custom_empty_registry,
        false,
    )?;
    assert_eq!(custom_empty_plan.agent_command, "mybot");
    assert!(custom_empty_plan.agent_args.is_empty());

    let custom_local_spawn =
        build_dispatch_spawn_command(&custom_empty_plan, &local_host, "/bin/zsh");
    assert_eq!(custom_local_spawn.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(custom_local_spawn.args.len(), 3);
    assert!(custom_local_spawn.args[2].contains("'mybot'"));
    assert!(!custom_local_spawn.args[2].contains("'mybot' '-l'"));

    let custom_remote_spawn =
        build_dispatch_spawn_command(&custom_empty_plan, &remote_host, "/bin/zsh");
    assert_eq!(custom_remote_spawn.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(custom_remote_spawn.args.len(), 3);
    assert!(custom_remote_spawn.args[2].contains("'mybot'"));
    assert!(!custom_remote_spawn.args[2].contains("'mybot' '-l'"));

    let _ = fs::remove_dir_all(&sandbox_root);
    Ok(())
}

#[test]
fn remote_git_probe_reuses_control_persist_socket_and_distinguishes_non_git_from_ssh_errors()
-> Result<(), CoreError> {
    let remote_cfg = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let expected_control_path = command_control_socket_path_checked(&remote_cfg)
        .map_err(CoreError::from)?
        .to_string_lossy()
        .into_owned();

    let dir_with_quote = "/workspace/it's a repo";
    let remote_cmd = build_remote_git_probe_command(dir_with_quote);
    assert!(remote_cmd.contains("git -C '"));
    assert!(remote_cmd.contains("'\\''"));
    assert!(remote_cmd.contains("remote get-url origin"));

    let args = build_remote_git_probe_ssh_args("devbox", Some(&remote_cfg), dir_with_quote);
    assert!(args.contains(&"-T".to_string()));
    assert!(args.contains(&"BatchMode=yes".to_string()));
    assert!(args.contains(&"ControlMaster=auto".to_string()));
    assert!(args.contains(&format!("ControlPath={expected_control_path}")));
    assert!(args.contains(&"ServerAliveInterval=15".to_string()));
    assert!(args.contains(&"ServerAliveCountMax=3".to_string()));
    assert!(args.contains(&"ControlPersist=600".to_string()));
    assert!(!args.contains(&"-L".to_string()));
    assert_eq!(
        args.get(args.len().saturating_sub(2)).map(String::as_str),
        Some("devbox")
    );

    let fallback_args = build_remote_git_probe_ssh_args("devbox", None, "/workspace");
    assert!(fallback_args.contains(&"-T".to_string()));
    assert!(fallback_args.contains(&"BatchMode=yes".to_string()));
    assert!(fallback_args.contains(&"ServerAliveInterval=15".to_string()));
    assert!(
        !fallback_args
            .iter()
            .any(|arg| arg.starts_with("ControlPath="))
    );

    let expected_slug = RepoSlug::parse("owo-workshop/owo-mux")?;
    assert_eq!(
        classify_remote_git_probe_output(Some(0), "git@github.com:owo-workshop/owo-mux.git\n", "")?,
        Some(expected_slug)
    );
    assert_eq!(
        classify_remote_git_probe_output(Some(0), "https://gitlab.com/a/b.git\n", "")?,
        None
    );
    assert_eq!(
        classify_remote_git_probe_output(Some(128), "", "fatal: not a git repository")?,
        None
    );
    assert_eq!(
        classify_remote_git_probe_output(Some(2), "", "error: No such remote 'origin'")?,
        None
    );
    for (exit_code, stderr) in [
        (Some(126), "permission denied"),
        (Some(127), "git: command not found"),
        (Some(137), "killed"),
        (Some(255), "ssh: connect to host devbox timed out"),
        (None, ""),
    ] {
        assert!(
            matches!(
                classify_remote_git_probe_output(exit_code, "", stderr),
                Err(CoreError::BackendFailure { context, .. }) if context == "remote git probe"
            ),
            "expected Err for remote probe exit code {exit_code:?}"
        );
    }
    Ok(())
}

/// Verifies local `gh` success never touches configured remote fallback runners.
#[test]
fn gh_ticket_source_local_success_skips_remote_fallback() -> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let local = FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
        exit_code: Some(0),
        stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
        stderr: String::new(),
    })]);
    let remote = FixtureGhRunner::with_outputs(Vec::new());
    let source =
        GhTicketSource::with_runner_and_fallbacks(local, vec![("devbox".to_string(), remote)]);

    let tickets = block_on_ready(source.list_open(&repo))?;
    assert_eq!(tickets.len(), 2);
    assert_eq!(source.runner().recorded_calls()?.len(), 1);
    assert_eq!(source.remote_runners()[0].1.recorded_calls()?.len(), 0);
    Ok(())
}

/// Verifies local `HTTP 401`, `not logged into`, `HTTP 404`, and spawn errors fall back to remote
/// `gh`, remember the working remote across calls in a sync cycle, and preserve stdin piping.
#[test]
fn gh_ticket_source_falls_back_to_remote_on_auth_404_and_spawn_errors_and_caches_remote()
-> Result<(), CoreError> {
    let repo_a = RepoSlug::parse("owo-workshop/demo-app")?;
    let repo_b = RepoSlug::parse("owo-workshop/demo-lib")?;

    for local_failure in [
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        }),
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "You are not logged into any GitHub hosts. To log in, run: gh auth login"
                .to_string(),
        }),
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Not Found (HTTP 404)".to_string(),
        }),
        Err(CoreError::backend(
            "spawn `gh`",
            "failed to invoke gh CLI: No such file or directory",
        )),
    ] {
        let local = FixtureGhRunner::with_outputs(vec![local_failure]);
        let remote = FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }),
        ]);
        let source =
            GhTicketSource::with_runner_and_fallbacks(local, vec![("devbox".to_string(), remote)]);

        let first = block_on_ready(source.list_open(&repo_a))?;
        assert_eq!(first.len(), 2);

        let second = block_on_ready(source.list_open(&repo_b))?;
        assert_eq!(second.len(), 2);

        block_on_ready(source.comment(&repo_b, 15, "Dispatched via devbox fallback"))?;

        assert_eq!(source.runner().recorded_calls()?.len(), 1);
        let remote_calls = source.remote_runners()[0].1.recorded_calls()?;
        assert_eq!(remote_calls.len(), 3);
        assert_eq!(
            remote_calls[2].1.as_deref(),
            Some("Dispatched via devbox fallback")
        );
    }
    Ok(())
}

/// Verifies clear auth diagnostics when both local and remote `gh` fail authentication, or when
/// local fails auth with no reachable remote, while preserving real 404s and non-auth HTTP 500s.
#[test]
fn gh_ticket_source_surfaces_clear_auth_error_and_preserves_real_404_and_500()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/demo-app")?;
    let expected_auth_hint = "GitHub CLI not authenticated — run gh auth login -h github.com";

    let both_auth_fail = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "To get started with GitHub CLI, please run:  gh auth login".to_string(),
            })]),
        )],
    );
    assert!(matches!(
        block_on_ready(both_auth_fail.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. }) if message.contains(expected_auth_hint)
    ));

    let local_404_remote_auth_fail = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Not Found (HTTP 404)".to_string(),
            }),
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Not Found (HTTP 404)".to_string(),
            }),
        ]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "authentication required".to_string(),
                }),
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "authentication required".to_string(),
                }),
            ]),
        )],
    );
    assert!(matches!(
        block_on_ready(local_404_remote_auth_fail.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. })
            if message.contains("HTTP 404") && !message.contains("gh auth login")
    ));
    assert_eq!(
        block_on_ready(local_404_remote_auth_fail.get(&repo, 999))?,
        None
    );

    let partial_json_stdout_with_500 = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: r#"[{"number":160,"title":"Fix HTTP 401 and HTTP 404 authentication"}]"#
                .to_string(),
            stderr: "gh: Internal Server Error (HTTP 500) on owner/authentication-service"
                .to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(Vec::new()),
        )],
    );
    assert!(matches!(
        block_on_ready(partial_json_stdout_with_500.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. })
            if message.contains("HTTP 500") && !message.contains("gh auth login")
    ));
    assert_eq!(
        partial_json_stdout_with_500.remote_runners()[0]
            .1
            .recorded_calls()?
            .len(),
        0
    );

    let local_auth_remote_unreachable = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![Err(CoreError::backend(
                "ssh devbox gh",
                "ssh: connect to host devbox: Operation timed out",
            ))]),
        )],
    );
    assert!(matches!(
        block_on_ready(local_auth_remote_unreachable.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. })
            if message.contains(expected_auth_hint) && message.contains("devbox")
    ));

    let both_404 = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Not Found (HTTP 404)".to_string(),
            }),
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Not Found (HTTP 404)".to_string(),
            }),
        ]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "gh: Not Found (HTTP 404)".to_string(),
                }),
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "gh: Not Found (HTTP 404)".to_string(),
                }),
            ]),
        )],
    );
    assert!(matches!(
        block_on_ready(both_404.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. })
            if message.contains("HTTP 404") && !message.contains("gh auth login")
    ));
    assert_eq!(block_on_ready(both_404.get(&repo, 999))?, None);

    let local_500 = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Internal Server Error (HTTP 500)".to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(Vec::new()),
        )],
    );
    assert!(matches!(
        block_on_ready(local_500.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. }) if message.contains("HTTP 500")
    ));
    assert_eq!(local_500.remote_runners()[0].1.recorded_calls()?.len(), 0);
    Ok(())
}

/// Verifies cached remote eviction when the preferred remote later fails, recovering local or failing over to a second remote.
#[test]
fn gh_ticket_source_evicts_failed_cached_remote_and_recovers_or_fails_over() -> Result<(), CoreError>
{
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let local = FixtureGhRunner::with_outputs(vec![
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        }),
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        }),
    ]);
    let devbox = FixtureGhRunner::with_outputs(vec![
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
            stderr: String::new(),
        }),
        Err(CoreError::backend(
            "ssh devbox gh",
            "ssh: connect to host devbox: Connection refused",
        )),
    ]);
    let studio = FixtureGhRunner::with_outputs(vec![
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
            stderr: String::new(),
        }),
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
            stderr: String::new(),
        }),
    ]);

    let source = GhTicketSource::with_runner_and_fallbacks(
        local,
        vec![
            ("devbox".to_string(), devbox),
            ("studio".to_string(), studio),
        ],
    );

    assert_eq!(block_on_ready(source.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(source.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(source.list_open(&repo))?.len(), 2);

    assert_eq!(source.remote_runners()[0].1.recorded_calls()?.len(), 2);
    assert_eq!(source.remote_runners()[1].1.recorded_calls()?.len(), 2);

    let local_recovery = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Bad credentials (HTTP 401)".to_string(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
        ]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![
                Ok(CommandOutput {
                    exit_code: Some(0),
                    stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                    stderr: String::new(),
                }),
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "gh: Bad credentials (HTTP 401)".to_string(),
                }),
            ]),
        )],
    );
    assert_eq!(block_on_ready(local_recovery.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(local_recovery.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(local_recovery.list_open(&repo))?.len(), 2);
    assert_eq!(local_recovery.runner().recorded_calls()?.len(), 3);
    assert_eq!(
        local_recovery.remote_runners()[0].1.recorded_calls()?.len(),
        2
    );
    Ok(())
}

/// Verifies remote SSH `gh` command building strictly validates aliases/args and escapes shell metacharacters.
#[test]
fn system_gh_runner_builds_safe_remote_ssh_args_and_rejects_invalid_inputs() -> Result<(), CoreError>
{
    let remote_cfg = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let expected_control_path = command_control_socket_path_checked(&remote_cfg)
        .map_err(CoreError::from)?
        .to_string_lossy()
        .into_owned();

    let gh_args = vec![
        "api".to_string(),
        "--paginate".to_string(),
        "repos/owner/it's$(whoami);rm -rf /".to_string(),
    ];
    let remote_cmd = SystemGhRunner::build_remote_gh_command(&gh_args)?;
    assert!(
        remote_cmd.starts_with(
            "export PATH=\"/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH\";"
        )
    );
    assert!(remote_cmd.contains("GH_PROMPT_DISABLED=1 gh "));
    assert!(remote_cmd.contains("'api'"));
    assert!(remote_cmd.contains("'--paginate'"));
    assert!(remote_cmd.contains("'repos/owner/it'\\''s$(whoami);rm -rf /'"));

    let ssh_args = SystemGhRunner::build_remote_ssh_args("devbox", Some(&remote_cfg), &gh_args)?;
    assert!(ssh_args.contains(&"-T".to_string()));
    assert!(ssh_args.contains(&"BatchMode=yes".to_string()));
    assert!(ssh_args.contains(&"ConnectTimeout=5".to_string()));
    assert!(ssh_args.contains(&"ControlMaster=auto".to_string()));
    assert!(ssh_args.contains(&format!("ControlPath={expected_control_path}")));
    assert_eq!(
        ssh_args
            .get(ssh_args.len().saturating_sub(3))
            .map(String::as_str),
        Some("--")
    );
    assert_eq!(
        ssh_args
            .get(ssh_args.len().saturating_sub(2))
            .map(String::as_str),
        Some("devbox")
    );
    assert_eq!(
        ssh_args.last().map(String::as_str),
        Some(remote_cmd.as_str())
    );

    for bad_alias in [
        "",
        "   ",
        "-oProxyCommand=evil",
        "devbox;rm",
        "devbox\nfoo",
        "a b",
    ] {
        assert!(
            matches!(
                SystemGhRunner::build_remote_ssh_args(bad_alias, None, &gh_args),
                Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "ssh_alias"
            ),
            "expected ssh_alias validation error for {bad_alias:?}"
        );
    }

    assert!(matches!(
        SystemGhRunner::build_remote_gh_command(&[]),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "gh_args"
    ));
    assert!(matches!(
        SystemGhRunner::build_remote_gh_command(&["api".to_string(), "bad\0arg".to_string()]),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "gh_args"
    ));

    let studio_cfg = RemoteHostConfig::new(HostId::new("studio"), "Mac Studio", "studio")
        .map_err(CoreError::from)?;
    let dup_devbox_cfg = RemoteHostConfig::new(HostId::new("devbox-dup"), "DevBox Dup", "devbox")
        .map_err(CoreError::from)?;
    let preferred_id = HostId::new("devbox");
    let prioritized = GhTicketSource::with_prioritized_remote_hosts(
        &[studio_cfg, remote_cfg, dup_devbox_cfg],
        Some(&preferred_id),
    );
    let ordered_aliases: Vec<&str> = prioritized
        .remote_runners()
        .iter()
        .map(|(alias, _)| alias.as_str())
        .collect();
    assert_eq!(ordered_aliases, vec!["devbox", "studio"]);

    for ok_code in [0, 1] {
        let output = CommandOutput {
            exit_code: Some(ok_code),
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(
            SystemGhRunner::classify_remote_exit("devbox", output.clone())?,
            output
        );
    }
    for (exit_code, stderr) in [
        (Some(126), "gh: permission denied"),
        (Some(127), "gh: command not found"),
        (
            Some(255),
            "ssh: connect to host devbox: Operation timed out",
        ),
        (None, ""),
    ] {
        assert!(
            matches!(
                SystemGhRunner::classify_remote_exit(
                    "devbox",
                    CommandOutput {
                        exit_code,
                        stdout: String::new(),
                        stderr: stderr.to_string(),
                    },
                ),
                Err(CoreError::BackendFailure { context, .. }) if context == "ssh devbox gh"
            ),
            "expected SSH transport/exec error for exit code {exit_code:?}"
        );
    }
    Ok(())
}

/// Verifies no-remote local auth failure diagnostics, cached-remote 404 handling, and split-account local recovery.
#[test]
fn gh_ticket_source_handles_no_remote_auth_and_cached_remote_404_boundaries()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let expected_auth_hint = "GitHub CLI not authenticated — run gh auth login -h github.com";

    let no_remote_auth =
        GhTicketSource::with_runner(FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        })]));
    assert!(matches!(
        block_on_ready(no_remote_auth.list_open(&repo)),
        Err(CoreError::BackendFailure { message, .. }) if message.contains(expected_auth_hint)
    ));

    let cached_after_401 = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Bad credentials (HTTP 401)".to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![
                Ok(CommandOutput {
                    exit_code: Some(0),
                    stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                    stderr: String::new(),
                }),
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "gh: Not Found (HTTP 404)".to_string(),
                }),
            ]),
        )],
    );
    assert_eq!(block_on_ready(cached_after_401.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(cached_after_401.get(&repo, 999))?, None);
    assert_eq!(cached_after_401.runner().recorded_calls()?.len(), 1);

    let split_account = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Not Found (HTTP 404)".to_string(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
        ]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![
                Ok(CommandOutput {
                    exit_code: Some(0),
                    stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                    stderr: String::new(),
                }),
                Ok(CommandOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "gh: Not Found (HTTP 404)".to_string(),
                }),
            ]),
        )],
    );
    assert_eq!(block_on_ready(split_account.list_open(&repo))?.len(), 2);
    assert_eq!(block_on_ready(split_account.list_open(&repo))?.len(), 2);
    assert_eq!(split_account.runner().recorded_calls()?.len(), 2);

    let graphql_claim_fallback = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "GraphQL: Could not resolve to a Repository with the name 'org/private'."
                .to_string(),
        })]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })]),
        )],
    );
    block_on_ready(graphql_claim_fallback.claim(&repo, 15))?;
    assert_eq!(
        graphql_claim_fallback.remote_runners()[0]
            .1
            .recorded_calls()?
            .len(),
        1
    );

    let expired_ttl_source = GhTicketSource::with_runner_and_fallbacks(
        FixtureGhRunner::with_outputs(vec![
            Ok(CommandOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "gh: Bad credentials (HTTP 401)".to_string(),
            }),
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            }),
        ]),
        vec![(
            "devbox".to_string(),
            FixtureGhRunner::with_outputs(vec![Ok(CommandOutput {
                exit_code: Some(0),
                stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
                stderr: String::new(),
            })]),
        )],
    )
    .with_fallback_cache_ttl(Duration::ZERO);
    assert_eq!(
        block_on_ready(expired_ttl_source.list_open(&repo))?.len(),
        2
    );
    assert_eq!(
        block_on_ready(expired_ttl_source.list_open(&repo))?.len(),
        2
    );
    assert_eq!(expired_ttl_source.runner().recorded_calls()?.len(), 2);
    assert_eq!(
        expired_ttl_source.remote_runners()[0]
            .1
            .recorded_calls()?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn worktree_setup_hook_prefers_owo_mux_and_falls_back_to_legacy_code_buddy_hook()
-> Result<(), CoreError> {
    assert_eq!(DEFAULT_TERM_PROGRAM, "OwOMux");

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sandbox_root = std::env::temp_dir().join(format!("owo-mux-hook-fallback-{unique}"));

    let legacy_repo = sandbox_root.join("legacy-repo");
    init_temp_git_repo(&legacy_repo, None)?;
    let legacy_hook_dir = legacy_repo.join(".code-buddy");
    fs::create_dir_all(&legacy_hook_dir)
        .map_err(|err| CoreError::backend("create legacy hook dir", err.to_string()))?;
    fs::write(
        legacy_hook_dir.join("setup.sh"),
        "#!/bin/sh\necho LEGACY_RAN > .hook-origin\n",
    )
    .map_err(|err| CoreError::backend("write legacy hook", err.to_string()))?;
    let commit_legacy = Command::new("git")
        .arg("-C")
        .arg(&legacy_repo)
        .args(["add", "."])
        .output()
        .map_err(|err| CoreError::backend("git add legacy", err.to_string()))?;
    assert!(commit_legacy.status.success());
    let commit_legacy = Command::new("git")
        .arg("-C")
        .arg(&legacy_repo)
        .args(["commit", "-m", "add legacy hook"])
        .output()
        .map_err(|err| CoreError::backend("git commit legacy", err.to_string()))?;
    assert!(commit_legacy.status.success());

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let tickets = parse_gh_issues_json(&repo, GH_SLURPED_ISSUES_FIXTURE)?;
    let local_host = Host::local(HostId::new("local"), "Local");

    let legacy_plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: legacy_repo.to_string_lossy().into_owned(),
        host_id: local_host.id.clone(),
        agent_command: "agy".into(),
    })?;
    assert!(legacy_plan.branch_name.starts_with("owo/"));

    let remote_script = build_remote_worktree_script(&legacy_plan);
    assert!(remote_script.contains(WORKTREE_SETUP_HOOK_RELATIVE_PATH));
    assert!(remote_script.contains(LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH));
    assert!(remote_script.contains(LEGACY_SETUP_HOOK_DEPRECATION_WARNING));
    assert!(remote_script.contains("OWO_MUX_SETUP_HOOK_RAN"));

    let resolved_legacy = resolve_worktree_setup_hook(&legacy_repo);
    assert_eq!(
        resolved_legacy.map(|(_, rel, is_legacy)| (rel, is_legacy)),
        Some((LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH, true))
    );

    let prepared_legacy = prepare_worktree_for_host(&legacy_plan, &local_host)?;
    assert!(prepared_legacy.setup_hook_ran);
    let legacy_marker =
        fs::read_to_string(Path::new(&legacy_plan.worktree_path).join(".hook-origin"))
            .map_err(|err| CoreError::backend("read legacy marker", err.to_string()))?;
    assert_eq!(legacy_marker.trim(), "LEGACY_RAN");

    let both_repo = sandbox_root.join("both-repo");
    init_temp_git_repo(
        &both_repo,
        Some("#!/bin/sh\necho PRIMARY_RAN > .hook-origin\n"),
    )?;
    let both_legacy_dir = both_repo.join(".code-buddy");
    fs::create_dir_all(&both_legacy_dir)
        .map_err(|err| CoreError::backend("create both legacy dir", err.to_string()))?;
    fs::write(
        both_legacy_dir.join("setup.sh"),
        "#!/bin/sh\necho LEGACY_RAN > .hook-origin\n",
    )
    .map_err(|err| CoreError::backend("write both legacy hook", err.to_string()))?;
    let add_both = Command::new("git")
        .arg("-C")
        .arg(&both_repo)
        .args(["add", "."])
        .output()
        .map_err(|err| CoreError::backend("git add both", err.to_string()))?;
    assert!(add_both.status.success());
    let commit_both = Command::new("git")
        .arg("-C")
        .arg(&both_repo)
        .args(["commit", "-m", "add both hooks"])
        .output()
        .map_err(|err| CoreError::backend("git commit both", err.to_string()))?;
    assert!(commit_both.status.success());

    let resolved_primary = resolve_worktree_setup_hook(&both_repo);
    assert_eq!(
        resolved_primary.map(|(_, rel, is_legacy)| (rel, is_legacy)),
        Some((WORKTREE_SETUP_HOOK_RELATIVE_PATH, false))
    );

    let both_plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: both_repo.to_string_lossy().into_owned(),
        host_id: local_host.id.clone(),
        agent_command: "agy".into(),
    })?;
    let prepared_both = prepare_worktree_for_host(&both_plan, &local_host)?;
    assert!(prepared_both.setup_hook_ran);
    let primary_marker =
        fs::read_to_string(Path::new(&both_plan.worktree_path).join(".hook-origin"))
            .map_err(|err| CoreError::backend("read primary marker", err.to_string()))?;
    assert_eq!(primary_marker.trim(), "PRIMARY_RAN");

    let cfg_dir = sandbox_root.join("cfg");
    let primary_cfg = cfg_dir.join("owo/mux.toml");
    let legacy_cfg = cfg_dir.join("code-buddy/config.toml");
    if let Some(legacy_parent) = legacy_cfg.parent() {
        fs::create_dir_all(legacy_parent)
            .map_err(|err| CoreError::backend("create legacy cfg dir", err.to_string()))?;
    }
    fs::write(
        &legacy_cfg,
        "[tickets]\nwatched_repos = [\"owo-workshop/owo-mux\"]\n",
    )
    .map_err(|err| CoreError::backend("write legacy cfg", err.to_string()))?;
    let (loaded_legacy, warn_legacy) =
        load_tickets_config_from_paths(&primary_cfg, Some(&legacy_cfg))?;
    assert_eq!(loaded_legacy.watched_repos.len(), 1);
    assert_eq!(warn_legacy, Some(LEGACY_CONFIG_DEPRECATION_WARNING));

    fs::create_dir_all(cfg_dir.join("owo"))
        .map_err(|err| CoreError::backend("create primary cfg dir", err.to_string()))?;
    fs::write(
        &primary_cfg,
        "[tickets]\nwatched_repos = [\"owo-workshop/owo-spec\"]\n",
    )
    .map_err(|err| CoreError::backend("write primary cfg", err.to_string()))?;
    let (loaded_primary, warn_primary) =
        load_tickets_config_from_paths(&primary_cfg, Some(&legacy_cfg))?;
    assert_eq!(
        loaded_primary.watched_repos[0].full_name(),
        "owo-workshop/owo-spec"
    );
    assert_eq!(warn_primary, None);

    let _ = fs::remove_dir_all(&sandbox_root);
    Ok(())
}
