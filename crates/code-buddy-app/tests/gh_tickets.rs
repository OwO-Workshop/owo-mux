use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::process::Command;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};
use std::time::{SystemTime, UNIX_EPOCH};

use code_buddy_app::{
    CommandOutput, GhCommandRunner, GhTicketSource, build_dispatch_spawn_command,
    discover_git_repo_from_dir, load_tickets_config_from_path, parse_gh_issue_json,
    parse_gh_issues_json, prepare_worktree_for_host, shell_single_quote,
};
use code_buddy_core::{
    CoreError, DispatchRequest, Host, HostId, RepoSlug, TicketSource, plan_worktree_dispatch,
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

struct FixtureGhRunner {
    responses: Mutex<Vec<Result<CommandOutput, CoreError>>>,
    calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
}

impl FixtureGhRunner {
    fn with_outputs(outputs: Vec<Result<CommandOutput, CoreError>>) -> Self {
        Self {
            responses: Mutex::new(outputs),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn recorded_calls(&self) -> Vec<(Vec<String>, Option<String>)> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl GhCommandRunner for FixtureGhRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<CommandOutput, CoreError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push((args.to_vec(), stdin.map(ToString::to_string)));
        }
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
  ]
]"#;

#[test]
fn gh_issues_json_parser_handles_slurp_sub_issues_blockers_surrogates_and_skips_prs()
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

    let malformed = parse_gh_issues_json(&repo, "{not valid json");
    assert!(matches!(malformed, Err(CoreError::BackendFailure { .. })));

    let single_pr = parse_gh_issue_json(
        &repo,
        r#"{"number":19,"title":"PR","state":"open","html_url":"https://github.com/a/b/pull/19","pull_request":{"url":"x"}}"#,
    )?;
    assert_eq!(single_pr, None);
    Ok(())
}

#[test]
fn gh_ticket_source_executes_list_get_not_found_claim_and_comment_via_runner_seam()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    let runner = FixtureGhRunner::with_outputs(vec![
        Ok(CommandOutput {
            exit_code: 0,
            stdout: GH_SLURPED_ISSUES_FIXTURE.to_string(),
            stderr: String::new(),
        }),
        Ok(CommandOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: "gh: Not Found (HTTP 404)".to_string(),
        }),
        Ok(CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Ok(CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
    ]);

    let source = GhTicketSource::with_runner(runner);

    let open = block_on_ready(source.list_open(&repo))?;
    assert_eq!(open.len(), 2);

    // HTTP 404 maps cleanly to Ok(None) (PROG-074).
    let missing = block_on_ready(source.get(&repo, 404))?;
    assert_eq!(missing, None);

    block_on_ready(source.claim(&repo, 15))?;
    block_on_ready(source.comment(&repo, 15, "Dispatched worktree session"))?;

    let calls = source.runner().recorded_calls();
    assert_eq!(calls.len(), 4);
    assert!(
        calls[0]
            .0
            .iter()
            .any(|arg| arg.contains("issues?state=open"))
    );
    assert_eq!(
        calls[2].0,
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
        calls[3].0,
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
    assert_eq!(calls[3].1.as_deref(), Some("Dispatched worktree session"));
    Ok(())
}

#[test]
fn load_tickets_config_from_path_returns_defaults_when_missing_and_errors_when_invalid()
-> Result<(), CoreError> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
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
    assert!(matches!(err, Err(CoreError::InvalidConfig { .. })));
    Ok(())
}

#[test]
fn worktree_dispatch_creates_real_git_worktree_runs_setup_hook_and_builds_safe_spawn_commands()
-> Result<(), CoreError> {
    assert_eq!(shell_single_quote("it's safe"), "'it'\\''s safe'");

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let sandbox_root = std::env::temp_dir().join(format!("cb-wt-test-{unique}"));
    let repo_dir = sandbox_root.join("demo-repo");
    fs::create_dir_all(&repo_dir)
        .map_err(|err| CoreError::backend("create temp repo", err.to_string()))?;

    let run_git = |args: &[&str]| -> Result<(), CoreError> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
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

    let setup_dir = repo_dir.join(".code-buddy");
    fs::create_dir_all(&setup_dir)
        .map_err(|err| CoreError::backend("create setup dir", err.to_string()))?;
    fs::write(
        setup_dir.join("setup.sh"),
        "#!/bin/sh\necho SETUP_RAN > .setup-marker\n",
    )
    .map_err(|err| CoreError::backend("write setup.sh", err.to_string()))?;
    run_git(&["add", "."])?;
    run_git(&["commit", "-m", "initial commit"])?;

    let repo_dir_str = repo_dir.to_string_lossy().into_owned();
    let discovered = discover_git_repo_from_dir(&repo_dir_str);
    assert_eq!(
        discovered.as_ref().map(|(slug, _)| slug.full_name()),
        Some("constdecimalserrno/demo-repo".to_string())
    );

    let repo = RepoSlug::parse("constdecimalserrno/demo-repo")?;
    let tickets = parse_gh_issues_json(&repo, GH_SLURPED_ISSUES_FIXTURE)?;
    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: tickets[0].clone(),
        repo_root: repo_dir_str,
        host_id: local_host.id.clone(),
        agent_command: "agy".into(),
    })?;

    let prepared = prepare_worktree_for_host(&plan, &local_host)?;
    assert_eq!(prepared.worktree_path, plan.worktree_path);
    assert!(prepared.setup_hook_ran);

    let marker_path = std::path::Path::new(&plan.worktree_path).join(".setup-marker");
    let marker_content = fs::read_to_string(&marker_path)
        .map_err(|err| CoreError::backend("read setup marker", err.to_string()))?;
    assert_eq!(marker_content.trim(), "SETUP_RAN");

    let local_spawn = build_dispatch_spawn_command(&plan, &local_host, "/bin/zsh");
    assert_eq!(local_spawn.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(
        local_spawn.working_directory.as_deref(),
        Some(plan.worktree_path.as_str())
    );
    assert!(local_spawn.args.iter().any(|arg| arg.contains("agy")));
    assert!(local_spawn.args.iter().any(|arg| arg.contains("-i")));

    let remote_host = Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini");
    let remote_spawn = build_dispatch_spawn_command(&plan, &remote_host, "/bin/zsh");
    assert_eq!(remote_spawn.program.as_deref(), Some("ssh"));
    assert_eq!(remote_spawn.args[0], "-t");
    assert_eq!(remote_spawn.args[1], "mini");
    assert!(remote_spawn.args[2].contains(&plan.worktree_path));

    let _ = fs::remove_dir_all(&sandbox_root);
    Ok(())
}
