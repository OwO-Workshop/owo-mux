use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};
use std::time::{SystemTime, UNIX_EPOCH};

use code_buddy_app::{
    CommandOutput, GhCommandRunner, GhTicketSource, build_dispatch_spawn_command,
    build_remote_git_probe_command, build_remote_git_probe_ssh_args, build_remote_worktree_script,
    classify_remote_git_probe_output, decode_working_directory_path, discover_git_repo_from_dir,
    load_tickets_config_from_path, parse_gh_issue_json, parse_gh_issues_json,
    prepare_worktree_for_host, shell_single_quote,
};
use code_buddy_core::{
    CoreError, DispatchRequest, Host, HostId, RemoteHostConfig, RepoSlug, TicketSource,
    default_control_socket_path, plan_worktree_dispatch,
};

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

struct FixtureGhRunner {
    responses: Mutex<Vec<Result<CommandOutput, CoreError>>>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl FixtureGhRunner {
    fn with_outputs(outputs: Vec<Result<CommandOutput, CoreError>>) -> Self {
        Self {
            responses: Mutex::new(outputs),
            calls: Mutex::new(Vec::new()),
        }
    }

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

const GH_SLURPED_ISSUES_FIXTURE: &str = r#"[
  [
    {
      "number": 15,
      "title": "Build: Tickets Panel & Dispatch \uD83D\uDE80",
      "state": "open",
      "html_url": "https://github.com/constdecimalserrno/code-buddy/issues/15",
      "body": "Part of #10\nDetails with \"quotes\" and \\backslash.",
      "labels": [{"name": "ready-for-agent"}, {"name": "runbook:03-implement"}],
      "assignees": [{"login": "constdecimalserrno"}],
      "parent_issue_url": "https://api.github.com/repos/constdecimalserrno/code-buddy/issues/10",
      "sub_issues_summary": {"total": 4, "completed": 1, "percent_completed": 25},
      "issue_dependencies_summary": {"blocked_by": 0, "total_blocked_by": 0, "blocking": 1, "total_blocking": 1}
    },
    {
      "number": 18,
      "title": "Build: MCP server",
      "state": "open",
      "html_url": "https://github.com/constdecimalserrno/code-buddy/issues/18",
      "body": "Blocked by: #12, #15",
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
      "html_url": "https://github.com/constdecimalserrno/code-buddy/pull/19",
      "body": "Pull request that must be filtered out",
      "labels": [],
      "assignees": [],
      "pull_request": {"url": "https://api.github.com/repos/constdecimalserrno/code-buddy/pulls/19"}
    }
  ],
  [
    {
      "number": 15,
      "title": "Duplicate across offset pages",
      "state": "open",
      "html_url": "https://github.com/constdecimalserrno/code-buddy/issues/15"
    }
  ]
]"#;

#[test]
fn gh_issues_json_parser_handles_slurp_dedup_surrogates_and_rejects_invalid_json()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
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
    assert!(t15.body.contains("\"quotes\""));

    let t18 = &tickets[1];
    assert_eq!(t18.number, 18);
    assert_eq!(t18.open_blocker_count, 4);
    assert_eq!(t18.blocked_by_numbers, vec![12, 15]);
    assert_eq!(t18.parent_number, None);

    // Reject malformed JSON, empty stdout, leading-zero numbers, and `+` inside `\uXXXX`.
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
    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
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
        // Regression test: HTTP 500 mentioning `/issues/404` MUST return Err, never Ok(None) (PROG-074).
        Ok(CommandOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "gh: Internal Server Error (HTTP 500) on repos/constdecimalserrno/code-buddy/issues/404".to_string(),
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

    // HTTP 404 maps cleanly to Ok(None).
    assert_eq!(block_on_ready(source.get(&repo, 404))?, None);

    // Non-404 error mentioning issue 404 propagates as Err.
    assert!(matches!(
        block_on_ready(source.get(&repo, 404)),
        Err(CoreError::BackendFailure { context, .. }) if context.contains("404")
    ));

    // Preconditions fail before invoking gh CLI (PROG-064).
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
            "constdecimalserrno/code-buddy",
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
            "constdecimalserrno/code-buddy",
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
    assert_eq!(defaults.default_host, HostId::new("mini"));
    assert_eq!(defaults.default_agent, "agy");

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
    run_git(&["config", "user.email", "test@code-buddy.local"])?;
    run_git(&["config", "user.name", "Code Buddy Test"])?;
    run_git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:constdecimalserrno/demo-repo.git",
    ])?;

    fs::write(repo_dir.join("README.md"), "# demo\n")
        .map_err(|err| CoreError::backend("write readme", err.to_string()))?;

    if let Some(script) = setup_script_contents {
        let setup_dir = repo_dir.join(".code-buddy");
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
        decode_working_directory_path("file://macbook.local/Users/dev/my%20repo"),
        Some("/Users/dev/my repo".to_string())
    );
    assert_eq!(
        decode_working_directory_path("/Volumes/Tabletop/Office/code-buddy"),
        Some("/Volumes/Tabletop/Office/code-buddy".to_string())
    );

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sandbox_root = std::env::temp_dir().join(format!("cb-wt-test-{unique}"));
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
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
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

    // Discovering from INSIDE the linked worktree resolves back to the main repo checkout (no nested -wt).
    let canonical_repo = fs::canonicalize(&repo_dir)
        .map_err(|err| CoreError::backend("canonicalize repo", err.to_string()))?;
    let discovered_from_wt = discover_git_repo_from_dir(&plan.worktree_path);
    assert_eq!(
        discovered_from_wt
            .as_ref()
            .and_then(|(_, root)| fs::canonicalize(root).ok()),
        Some(canonical_repo)
    );

    // Duplicate worktree dispatch fails cleanly before mutating disk.
    assert!(matches!(
        prepare_worktree_for_host(&plan, &local_host),
        Err(CoreError::BackendFailure { context, .. }) if context == "git worktree add"
    ));

    // Failing .code-buddy/setup.sh rolls back both the worktree directory and branch cleanly.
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
        Err(CoreError::BackendFailure { context, .. }) if context == "run .code-buddy/setup.sh"
    ));
    assert!(!Path::new(&failing_plan.worktree_path).exists());

    // Repo without .code-buddy/setup.sh creates worktree with setup_hook_ran == false.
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

    // Spawn commands for local agy, local explicit shell, remote SSH, and remote script checks.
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

    let remote_host = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");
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

    let _ = fs::remove_dir_all(&sandbox_root);
    Ok(())
}

#[test]
fn remote_git_probe_reuses_control_persist_socket_and_distinguishes_non_git_from_ssh_errors()
-> Result<(), CoreError> {
    let remote_cfg =
        RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini").map_err(CoreError::from)?;
    let expected_control_path = default_control_socket_path(&remote_cfg)
        .to_string_lossy()
        .into_owned();

    let dir_with_quote = "/Volumes/Tabletop/Office/it's a repo";
    let remote_cmd = build_remote_git_probe_command(dir_with_quote);
    assert!(remote_cmd.contains("git -C '"));
    assert!(remote_cmd.contains("'\\''"));
    assert!(remote_cmd.contains("remote get-url origin"));

    let args = build_remote_git_probe_ssh_args("mini", Some(&remote_cfg), dir_with_quote);
    assert!(args.contains(&"-T".to_string()));
    assert!(args.contains(&"BatchMode=yes".to_string()));
    assert!(args.contains(&"ControlMaster=no".to_string()));
    assert!(args.contains(&format!("ControlPath={expected_control_path}")));
    assert!(args.contains(&"ServerAliveInterval=15".to_string()));
    assert!(args.contains(&"ServerAliveCountMax=3".to_string()));
    assert!(!args.iter().any(|arg| arg.starts_with("ControlPersist=")));
    assert!(!args.contains(&"-L".to_string()));
    assert_eq!(
        args.get(args.len().saturating_sub(2)).map(String::as_str),
        Some("mini")
    );

    let fallback_args = build_remote_git_probe_ssh_args("mini", None, "/Volumes/Tabletop/Office");
    assert!(fallback_args.contains(&"-T".to_string()));
    assert!(fallback_args.contains(&"BatchMode=yes".to_string()));
    assert!(fallback_args.contains(&"ServerAliveInterval=15".to_string()));
    assert!(
        !fallback_args
            .iter()
            .any(|arg| arg.starts_with("ControlPath="))
    );

    let expected_slug = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    assert_eq!(
        classify_remote_git_probe_output(
            Some(0),
            "git@github.com:constdecimalserrno/code-buddy.git\n",
            ""
        )?,
        Some(expected_slug)
    );
    // Non-GitHub remote or git exit 128 / 2 ("not a git repository" / no origin) maps cleanly to Ok(None).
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
    // Shell exec errors (126/127), signal kills (>= 129), SSH transport failure (255), or signal exit (None)
    // must return Err so the negative cache is never poisoned.
    for (exit_code, stderr) in [
        (Some(126), "permission denied"),
        (Some(127), "git: command not found"),
        (Some(137), "killed"),
        (Some(255), "ssh: connect to host mini timed out"),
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
