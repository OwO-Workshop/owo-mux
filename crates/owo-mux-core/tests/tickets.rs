use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(feature = "sim")]
use std::future::Future;
#[cfg(feature = "sim")]
use std::pin::Pin;
#[cfg(feature = "sim")]
use std::task::{Context, Poll, Waker};

use owo_mux_core::{
    ActiveRepoResolution, CockpitController, CoreError, DEFAULT_DISPATCH_AGENT,
    DEFAULT_DISPATCH_HOST, DispatchRequest, Host, HostId, KanbanBoardColumns, KanbanTicket,
    NEEDS_INFO_LABEL, NEEDS_TRIAGE_LABEL, READY_FOR_AGENT_LABEL, READY_FOR_HUMAN_LABEL,
    RUNBOOK_TOTAL_STEPS, RepoSlug, RunbookPopoverStep, RunbookProgressPopoverView,
    RunbookStepProgress, RunbookStepStatus, SessionId, SessionStatus,
    StaleTicketsAutoRefreshInput, SubIssueProgress,
    TICKET_SPINNER_FRAME_DURATION_MS, TICKET_SPINNER_FRAMES, TICKET_SYNC_STALE_THRESHOLD_MS,
    TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS, TicketFilter, TicketId, TicketRecord, TicketStageTone,
    TicketState, TicketStatusBarView, TicketSyncErrorKind, TicketSyncPhase, TicketsStatusBarInput,
    TicketsStatusTone, agent_skip_permissions_flag, apply_skip_permissions_flag,
    build_agent_invocation, build_agent_invocation_with_options, build_ticket_dispatch_prompt,
    classify_ticket_sync_error, collect_unprobed_session_dirs, decode_working_directory_path,
    extract_fallback_blockers, extract_fallback_parent, format_relative_sync_age, group_tickets,
    is_ticket_sync_stale, is_tickets_drawer_visible, match_configured_repo_for_dir,
    merge_repo_ticket_records, merge_watched_repos, next_relative_age_boundary_ms,
    parse_github_remote_url, parse_runbook_rollout_checklist, parse_runbook_step_label,
    parse_tickets_config, plan_worktree_dispatch, plan_worktree_dispatch_with_skip_permissions,
    project_kanban_columns, project_runbook_progress_popover, project_ticket_status_bar,
    project_tickets_status_bar, resolve_active_session_repo, should_auto_refresh_stale_tickets,
    should_auto_refresh_visible_tickets, slugify_issue_title, tickets_next_deadline_ms,
};
#[cfg(feature = "sim")]
use owo_mux_core::{SimTicketSource, TicketSource};

#[cfg(feature = "sim")]
fn block_on_ready<T, F: Future<Output = Result<T, CoreError>>>(future: F) -> Result<T, CoreError> {
    let mut cx = Context::from_waker(Waker::noop());
    let mut pinned = Box::pin(future);
    match Pin::as_mut(&mut pinned).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => Err(CoreError::backend(
            "block_on_ready",
            "expected SimTicketSource future to complete immediately",
        )),
    }
}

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
fn repo_slug_validates_and_normalizes_case() -> Result<(), CoreError> {
    let valid = RepoSlug::parse("OwO-Workshop/OwO-Mux")?;
    assert_eq!(valid.owner(), "owo-workshop");
    assert_eq!(valid.name(), "owo-mux");
    assert_eq!(valid.full_name(), "owo-workshop/owo-mux");
    let ticket_id = valid.ticket_id(15);
    assert_eq!(ticket_id, TicketId::new("owo-workshop/owo-mux#15"));
    assert_eq!(RepoSlug::from_ticket_id(&ticket_id), Some(valid));

    for bad in [
        "",
        "no-slash",
        "/missing-owner",
        "missing-repo/",
        "owner/repo/extra",
        "owner/..",
        "../repo",
        "owner/has space",
    ] {
        assert_eq!(
            RepoSlug::parse(bad),
            Err(CoreError::InvalidRepoSlug(bad.to_string())),
            "expected invalid slug for {bad:?}"
        );
    }
    Ok(())
}

#[cfg(feature = "sim")]
#[test]
fn sim_ticket_source_lists_gets_claims_comments_and_injects_errors() -> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let other_repo = RepoSlug::parse("constdecimalserrno/other-repo")?;
    let source = SimTicketSource::new();

    let mut closed_ticket = sample_ticket(&repo, 11, "Done shell");
    closed_ticket.is_open = false;

    source.seed_ticket(sample_ticket(&repo, 15, "Tickets panel"))?;
    source.seed_ticket(closed_ticket)?;
    source.seed_ticket(sample_ticket(&other_repo, 1, "Other repo issue"))?;

    let open = block_on_ready(source.list_open(&repo))?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].number, 15);

    let found = block_on_ready(source.get(&repo, 15))?;
    assert_eq!(found.as_ref().map(|t| t.number), Some(15));

    let missing = block_on_ready(source.get(&repo, 999))?;
    assert_eq!(missing, None);

    let pending_claim = source.claim(&repo, 15);
    assert!(source.claimed_tickets()?.is_empty());
    block_on_ready(pending_claim)?;
    block_on_ready(source.comment(&repo, 15, "Claimed by agent"))?;
    assert_eq!(source.claimed_tickets()?, vec![(repo.clone(), 15)]);
    assert_eq!(
        source.recorded_comments()?,
        vec![(repo.clone(), 15, "Claimed by agent".to_string())]
    );

    source.fail_next_call("gh list_open", "auth expired")?;
    assert_eq!(
        block_on_ready(source.list_open(&repo)),
        Err(CoreError::backend("gh list_open", "auth expired"))
    );
    Ok(())
}

#[test]
fn grouping_classifies_frontier_active_blocked_and_counts_active_blockers() -> Result<(), CoreError>
{
    let main_repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let side_repo = RepoSlug::parse("owo-workshop/side-project")?;

    let mut t12_active = sample_ticket(&main_repo, 12, "Session state machine");
    t12_active.labels.push(READY_FOR_AGENT_LABEL.into());

    let mut t15_ready = sample_ticket(&main_repo, 15, "Tickets panel");
    t15_ready.labels.push(READY_FOR_AGENT_LABEL.into());

    let t16_unlabeled = sample_ticket(&main_repo, 16, "Keep alive toggle");

    let mut t18_native_blocked = sample_ticket(&main_repo, 18, "MCP server");
    t18_native_blocked.open_blocker_count = 4;

    let mut t19_fallback_blocked = sample_ticket(&main_repo, 19, "Follow-up task");
    t19_fallback_blocked.blocked_by_numbers = vec![11, 15, 19];

    let mut t20_closed_blocker = sample_ticket(&main_repo, 20, "Unblocked after #11 closed");
    t20_closed_blocker.blocked_by_numbers = vec![11];

    let mut t21_closed = sample_ticket(&main_repo, 21, "Already closed");
    t21_closed.is_open = false;

    let mut side_ready = sample_ticket(&side_repo, 3, "Side repo ticket");
    side_ready.labels.push(READY_FOR_AGENT_LABEL.into());

    let records = vec![
        t16_unlabeled,
        t12_active.clone(),
        t15_ready,
        t18_native_blocked,
        t19_fallback_blocked,
        t20_closed_blocker,
        t21_closed,
        side_ready,
    ];

    let mut linked = HashMap::new();
    linked.insert(t12_active.id.clone(), SessionId::new(7));

    let all_grouped = group_tickets(
        &records,
        &linked,
        TicketFilter::AllWatchedRepos,
        Some(&main_repo),
    );
    assert_eq!(all_grouped.active.len(), 1);
    assert_eq!(all_grouped.active[0].record.number, 12);
    assert_eq!(all_grouped.active[0].state, TicketState::Active);
    assert_eq!(
        all_grouped.active[0].linked_session_id,
        Some(SessionId::new(7))
    );

    let frontier_ids: Vec<String> = all_grouped
        .frontier
        .iter()
        .map(|g| format!("{}#{}", g.record.repository.name(), g.record.number))
        .collect();
    assert_eq!(
        frontier_ids,
        vec!["owo-mux#15", "side-project#3", "owo-mux#16", "owo-mux#20",]
    );

    let blocked_summary: Vec<(u64, u32)> = all_grouped
        .blocked
        .iter()
        .map(|g| (g.record.number, g.active_blocker_count))
        .collect();
    assert_eq!(blocked_summary, vec![(18, 4), (19, 1)]);

    let current_only = group_tickets(
        &records,
        &linked,
        TicketFilter::CurrentRepo,
        Some(&main_repo),
    );
    assert_eq!(current_only.total_count(), 6);
    assert!(
        current_only
            .frontier
            .iter()
            .all(|g| g.record.repository == main_repo)
    );

    let no_current = group_tickets(&records, &linked, TicketFilter::CurrentRepo, None);
    assert_eq!(no_current.total_count(), 0);
    Ok(())
}

#[test]
fn fallback_body_parsers_extract_blockers_and_parent_respecting_boundaries() {
    let body = "Part of #10\nBlocked by: #12, #15 and (#17), ignore https://example.com/#99 and other/repo#88\n\nDetails follow.";
    assert_eq!(extract_fallback_parent(body), Some(10));
    assert_eq!(extract_fallback_blockers(body), vec![12, 15, 17]);

    assert_eq!(extract_fallback_parent("No parent line here"), None);
    assert!(extract_fallback_blockers("No blockers here").is_empty());
}

#[test]
fn config_parser_validates_known_sections_and_skips_foreign_sections() -> Result<(), CoreError> {
    let empty = parse_tickets_config("")?;
    assert!(empty.watched_repos.is_empty());
    assert_eq!(DEFAULT_DISPATCH_HOST, "local");
    assert_eq!(empty.default_host, HostId::new(DEFAULT_DISPATCH_HOST));
    assert_eq!(empty.default_agent, DEFAULT_DISPATCH_AGENT);
    assert!(empty.repo_paths.is_empty());

    let toml_text = r#"
# Watched GitHub repositories
[tickets]
watched_repos = [
  "OwO-Workshop/OwO-Mux",
  "constdecimalserrno/harness",
]

[dispatch]
default_host = "local"
default_agent = "claude"

[repos]
"owo-workshop/owo-mux" = "/workspace/owo-mux"

[hosts]
# Foreign sections using richer TOML syntax must not break Tickets config loading.
ssh.devbox = { alias = "devbox", persist = true }
notes = """
multiline string in foreign section
"""
"#;

    let parsed = parse_tickets_config(toml_text)?;
    assert_eq!(
        parsed.watched_repos,
        vec![
            RepoSlug::parse("owo-workshop/owo-mux")?,
            RepoSlug::parse("constdecimalserrno/harness")?,
        ]
    );
    assert_eq!(parsed.default_host, HostId::new("local"));
    assert_eq!(parsed.default_agent, "claude");
    assert_eq!(
        parsed
            .repo_paths
            .get(&RepoSlug::parse("owo-workshop/owo-mux")?)
            .map(String::as_str),
        Some("/workspace/owo-mux")
    );

    assert!(matches!(
        parse_tickets_config("[tickets]\nwatched_repos = [\"invalid-slug\"]\n"),
        Err(CoreError::InvalidConfig { key, .. }) if key == "tickets.watched_repos"
    ));
    assert!(matches!(
        parse_tickets_config("[tickets]\nwatched_repo = []\n"),
        Err(CoreError::InvalidConfig { key, .. }) if key == "tickets.watched_repo"
    ));
    assert!(matches!(
        parse_tickets_config("[dispatch]\ndefault_host = \"-oProxyCommand=bad\"\n"),
        Err(CoreError::InvalidConfig { key, .. }) if key == "dispatch.default_host"
    ));
    assert!(matches!(
        parse_tickets_config("[dispatch]\ndefault_agent = \"claude --model opus\"\n"),
        Err(CoreError::InvalidConfig { key, .. }) if key == "dispatch.default_agent"
    ));
    assert!(matches!(
        parse_tickets_config("[tickets\nwatched_repos = []\n"),
        Err(CoreError::InvalidConfig { key, .. }) if key == "line 1"
    ));
    Ok(())
}

#[test]
fn github_remote_url_parser_and_watched_repo_merger_deduplicate_case_insensitively()
-> Result<(), CoreError> {
    let expected = RepoSlug::parse("owo-workshop/owo-mux")?;
    for url in [
        "https://github.com/owo-workshop/owo-mux.git",
        "https://github.com/OwO-Workshop/OwO-Mux",
        "git@github.com:owo-workshop/owo-mux.git",
        "ssh://git@github.com/owo-workshop/owo-mux.git",
    ] {
        assert_eq!(
            parse_github_remote_url(url),
            Some(expected.clone()),
            "failed to parse remote URL {url}"
        );
    }
    assert_eq!(parse_github_remote_url("https://gitlab.com/a/b.git"), None);

    let other = RepoSlug::parse("constdecimalserrno/other")?;
    let merged = merge_watched_repos(
        std::slice::from_ref(&expected),
        &[expected.clone(), other.clone()],
    );
    assert_eq!(merged, vec![expected, other]);
    Ok(())
}

#[test]
fn worktree_dispatch_planner_builds_paths_branches_and_validates_fields() -> Result<(), CoreError> {
    assert_eq!(
        slugify_issue_title("Build: Right-hand GitHub Issues Tickets Panel & 1-click Dispatch!"),
        "build-right-hand-github-issues-tickets-panel-1-c"
    );
    assert_eq!(slugify_issue_title("!!!"), "ticket");

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let ticket = sample_ticket(&repo, 15, "Build: Right-hand Tickets Panel");

    let default_plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: ticket.clone(),
        repo_root: "/workspace/owo-mux".into(),
        host_id: HostId::new(DEFAULT_DISPATCH_HOST),
        agent_command: DEFAULT_DISPATCH_AGENT.into(),
    })?;
    assert_eq!(default_plan.agent_command, "zsh");
    assert!(default_plan.agent_args.is_empty());

    let plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: ticket.clone(),
        repo_root: "/workspace/owo-mux".into(),
        host_id: HostId::new(DEFAULT_DISPATCH_HOST),
        agent_command: "agy".into(),
    })?;

    assert_eq!(plan.worktree_parent_dir, "/workspace/owo-mux-wt");
    assert_eq!(plan.worktree_path, "/workspace/owo-mux-wt/issue-15");
    assert_eq!(plan.branch_name, "owo/15-build-right-hand-tickets-panel");
    assert_eq!(plan.host_id, HostId::new("local"));
    assert_eq!(plan.agent_command, "agy");
    assert_eq!(plan.agent_args.len(), 2);
    assert_eq!(plan.agent_args[0], "-i");
    assert!(plan.agent_args[1].contains(&ticket.url));
    assert!(plan.agent_args[1].contains(&ticket.title));

    assert_eq!(
        build_agent_invocation("claude", "seed prompt"),
        vec!["seed prompt".to_string()]
    );
    assert_eq!(
        build_agent_invocation("codex", "seed prompt"),
        vec!["seed prompt".to_string()]
    );
    assert!(build_agent_invocation("zsh", "seed prompt").is_empty());

    assert_eq!(
        agent_skip_permissions_flag("agy"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        agent_skip_permissions_flag("/opt/homebrew/bin/agy"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        agent_skip_permissions_flag("claude"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        agent_skip_permissions_flag("/usr/local/bin/claude"),
        Some("--dangerously-skip-permissions")
    );
    assert_eq!(
        agent_skip_permissions_flag("codex"),
        Some("--dangerously-bypass-approvals-and-sandbox")
    );
    assert_eq!(
        agent_skip_permissions_flag("/opt/homebrew/bin/codex"),
        Some("--dangerously-bypass-approvals-and-sandbox")
    );
    assert_eq!(agent_skip_permissions_flag("zsh"), None);
    assert_eq!(agent_skip_permissions_flag("custom-agent"), None);

    assert_eq!(
        build_agent_invocation_with_options("agy", "seed prompt", false),
        vec!["-i".to_string(), "seed prompt".to_string()]
    );
    assert_eq!(
        build_agent_invocation_with_options("agy", "seed prompt", true),
        vec![
            "--dangerously-skip-permissions".to_string(),
            "-i".to_string(),
            "seed prompt".to_string(),
        ]
    );
    assert_eq!(
        build_agent_invocation_with_options("claude", "seed prompt", false),
        vec!["seed prompt".to_string()]
    );
    assert_eq!(
        build_agent_invocation_with_options("claude", "seed prompt", true),
        vec![
            "--dangerously-skip-permissions".to_string(),
            "seed prompt".to_string(),
        ]
    );
    assert_eq!(
        build_agent_invocation_with_options("codex", "seed prompt", false),
        vec!["seed prompt".to_string()]
    );
    assert_eq!(
        build_agent_invocation_with_options("codex", "seed prompt", true),
        vec![
            "--dangerously-bypass-approvals-and-sandbox".to_string(),
            "seed prompt".to_string(),
        ]
    );
    assert!(build_agent_invocation_with_options("zsh", "seed prompt", true).is_empty());
    assert_eq!(
        build_agent_invocation_with_options("custom-agent", "seed prompt", true),
        vec!["seed prompt".to_string()]
    );

    assert_eq!(
        apply_skip_permissions_flag("claude", vec!["hello".into()], false),
        vec!["hello".to_string()]
    );
    assert_eq!(
        apply_skip_permissions_flag("claude", vec!["hello".into()], true),
        vec![
            "--dangerously-skip-permissions".to_string(),
            "hello".to_string(),
        ]
    );
    assert_eq!(
        apply_skip_permissions_flag(
            "claude",
            vec!["--dangerously-skip-permissions".into(), "hello".into(),],
            true
        ),
        vec![
            "--dangerously-skip-permissions".to_string(),
            "hello".to_string(),
        ]
    );

    let skip_plan = plan_worktree_dispatch_with_skip_permissions(
        &DispatchRequest {
            ticket: ticket.clone(),
            repo_root: "/workspace/owo-mux".into(),
            host_id: HostId::new(DEFAULT_DISPATCH_HOST),
            agent_command: "codex".into(),
        },
        true,
    )?;
    assert_eq!(skip_plan.agent_args.len(), 2);
    assert_eq!(
        skip_plan.agent_args[0],
        "--dangerously-bypass-approvals-and-sandbox"
    );
    assert!(skip_plan.agent_args[1].contains(&ticket.url));

    assert!(matches!(
        plan_worktree_dispatch(&DispatchRequest {
            ticket: ticket.clone(),
            repo_root: "   ".into(),
            host_id: HostId::new("devbox"),
            agent_command: "agy".into(),
        }),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "repo_root"
    ));
    assert!(matches!(
        plan_worktree_dispatch(&DispatchRequest {
            ticket: ticket.clone(),
            repo_root: "/tmp/demo".into(),
            host_id: HostId::new("-oBad"),
            agent_command: "agy".into(),
        }),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "host_id"
    ));
    assert!(matches!(
        plan_worktree_dispatch(&DispatchRequest {
            ticket,
            repo_root: "/tmp/demo".into(),
            host_id: HostId::new("devbox"),
            agent_command: "agy --bad".into(),
        }),
        Err(CoreError::InvalidDispatchRequest { field, .. }) if field == "agent_command"
    ));
    Ok(())
}

#[test]
fn controller_links_relinks_and_closes_ticket_session_and_buddy_cleanly() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    assert!(matches!(
        controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox")),
        Err(CoreError::BackendFailure { context, .. }) if context == "register host"
    ));

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let ticket_15 = sample_ticket(&repo, 15, "Tickets panel");
    let ticket_16 = sample_ticket(&repo, 16, "Keep alive");
    controller.sync_tickets(vec![
        ticket_15.to_domain_ticket(TicketState::Frontier, None),
        ticket_16.to_domain_ticket(TicketState::Frontier, None),
    ]);

    let s1 = controller.create_session(&HostId::new("local"), "shell-1".into(), None)?;
    let s2 = controller.create_session(
        &HostId::new("devbox"),
        "#15 Tickets panel".into(),
        Some("/workspace/owo-mux-wt/issue-15".into()),
    )?;
    controller.focus_session(s1)?;
    assert_eq!(controller.active_session_id(), Some(s1));

    controller.link_session_to_ticket(
        s2,
        ticket_15.id.clone(),
        Some("#15 Tickets panel".into()),
    )?;
    assert_eq!(
        controller
            .session(s2)
            .and_then(|s| s.linked_ticket_id.as_ref()),
        Some(&ticket_15.id)
    );
    assert_eq!(
        controller
            .buddy_for_session(s2)
            .and_then(|b| b.note.as_deref()),
        Some("#15 Tickets panel")
    );
    assert_eq!(controller.tickets()[0].linked_session_id, Some(s2));
    assert_eq!(controller.tickets()[0].state, TicketState::Active);

    assert_eq!(controller.focus_ticket_session(&ticket_15.id)?, s2);
    assert_eq!(controller.active_session_id(), Some(s2));

    controller.link_session_to_ticket(s1, ticket_15.id.clone(), Some("#15 moved".into()))?;
    assert_eq!(
        controller
            .session(s2)
            .and_then(|s| s.linked_ticket_id.as_ref()),
        None
    );
    assert_eq!(
        controller
            .buddy_for_session(s2)
            .and_then(|b| b.note.as_deref()),
        None
    );

    controller.close_session(s1)?;
    assert_eq!(controller.tickets()[0].linked_session_id, None);
    assert_eq!(controller.tickets()[0].state, TicketState::Frontier);

    let unknown_ticket = TicketId::new("owo-workshop/owo-mux#999");
    assert_eq!(
        controller.focus_ticket_session(&unknown_ticket),
        Err(CoreError::UnknownTicket(unknown_ticket))
    );
    Ok(())
}

#[test]
fn decode_working_directory_normalizes_osc7_uris_and_trailing_slashes() {
    assert_eq!(
        decode_working_directory_path("file://laptop.local/home/user/my%20repo/"),
        Some("/home/user/my repo".to_string())
    );
    assert_eq!(
        decode_working_directory_path("file:///workspace/owo-mux"),
        Some("/workspace/owo-mux".to_string())
    );
    assert_eq!(
        decode_working_directory_path("/workspace/owo-mux///"),
        Some("/workspace/owo-mux".to_string())
    );
    assert_eq!(decode_working_directory_path("/"), Some("/".to_string()));
    assert_eq!(
        decode_working_directory_path("file://localhost/"),
        Some("/".to_string())
    );
    assert_eq!(decode_working_directory_path("   "), None);
    assert_eq!(decode_working_directory_path("file://no-path"), None);
    assert_eq!(
        decode_working_directory_path("file://localhost/bad%ZZescape"),
        None
    );
    assert_eq!(
        decode_working_directory_path("file://localhost/bad%00path"),
        None
    );
    assert_eq!(decode_working_directory_path("/bad\0path"), None);
}

#[test]
fn match_configured_repo_matches_subdirectories_worktrees_and_longest_prefix()
-> Result<(), CoreError> {
    let owo_mux = RepoSlug::parse("owo-workshop/owo-mux")?;
    let nested = RepoSlug::parse("constdecimalserrno/nested-inner")?;
    let other = RepoSlug::parse("owo-workshop/owo-mux-extra")?;

    let mut repo_paths = BTreeMap::new();
    repo_paths.insert(owo_mux.clone(), "/workspace/owo-mux/".to_string());
    repo_paths.insert(
        nested.clone(),
        "/workspace/owo-mux/vendor/nested-inner".to_string(),
    );
    repo_paths.insert(other.clone(), "/workspace/owo-mux-extra".to_string());

    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux", &repo_paths),
        Some(owo_mux.clone())
    );
    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux/crates/owo-mux-app", &repo_paths),
        Some(owo_mux.clone())
    );
    assert_eq!(
        match_configured_repo_for_dir(
            "file://devbox.local/workspace/owo-mux-wt/30-current-repo-tickets/crates",
            &repo_paths
        ),
        Some(owo_mux.clone())
    );
    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux-wt", &repo_paths),
        Some(owo_mux.clone())
    );

    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux/vendor/nested-inner/src", &repo_paths),
        Some(nested)
    );

    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux-extra/src", &repo_paths),
        Some(other)
    );
    assert_eq!(
        match_configured_repo_for_dir("/workspace/owo-mux-wt-other", &repo_paths),
        None
    );
    assert_eq!(match_configured_repo_for_dir("/tmp", &repo_paths), None);
    Ok(())
}

#[test]
fn merge_repo_ticket_records_replaces_target_repo_without_clobbering_others()
-> Result<(), CoreError> {
    let repo_a = RepoSlug::parse("constdecimalserrno/repo-a")?;
    let repo_b = RepoSlug::parse("constdecimalserrno/repo-b")?;

    let mut records = vec![
        sample_ticket(&repo_a, 1, "Old A #1"),
        sample_ticket(&repo_b, 10, "Keep B #10"),
    ];

    merge_repo_ticket_records(
        &mut records,
        &repo_a,
        vec![
            sample_ticket(&repo_a, 2, "New A #2"),
            sample_ticket(&repo_a, 3, "New A #3"),
        ],
    );

    assert_eq!(records.len(), 3);
    assert!(
        records
            .iter()
            .any(|r| r.repository == repo_b && r.number == 10)
    );
    assert!(
        records
            .iter()
            .any(|r| r.repository == repo_a && r.number == 2)
    );
    assert!(
        records
            .iter()
            .any(|r| r.repository == repo_a && r.number == 3)
    );
    assert!(
        !records
            .iter()
            .any(|r| r.repository == repo_a && r.number == 1)
    );

    merge_repo_ticket_records(&mut records, &repo_a, Vec::new());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].repository, repo_b);
    Ok(())
}

#[cfg(feature = "sim")]
#[test]
fn active_repo_resolution_and_current_repo_auto_fetch_work_for_unconfigured_local_and_remote_sessions()
-> Result<(), CoreError> {
    let local = HostId::new("local");
    let devbox = HostId::new("devbox");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    controller.register_host(Host::remote_ssh(devbox.clone(), "Dev Box", "devbox"))?;

    let configured_repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let unconfigured_remote_repo = RepoSlug::parse("constdecimalserrno/secret-side-project")?;
    let mut repo_paths = BTreeMap::new();
    repo_paths.insert(configured_repo.clone(), "/workspace/owo-mux".to_string());
    let mut dir_repo_cache: HashMap<(HostId, String), Option<RepoSlug>> = HashMap::new();

    let local_session = controller.create_session(
        &local,
        "zsh".into(),
        Some("file://local.local/workspace/owo-mux-wt/30-current-repo-tickets/".into()),
    )?;
    assert_eq!(
        resolve_active_session_repo(
            &controller,
            &repo_paths,
            &dir_repo_cache,
            &local,
            Some("/tmp"),
        ),
        ActiveRepoResolution::Resolved(Some(configured_repo.clone()))
    );

    let remote_session = controller.create_session(
        &devbox,
        "devbox:0".into(),
        Some("/workspace/secret-side-project/src/".into()),
    )?;
    assert_eq!(
        resolve_active_session_repo(
            &controller,
            &repo_paths,
            &dir_repo_cache,
            &local,
            Some("/workspace/owo-mux"),
        ),
        ActiveRepoResolution::NeedsBackgroundLookup {
            host_id: devbox.clone(),
            normalized_dir: "/workspace/secret-side-project/src".to_string(),
        }
    );

    dir_repo_cache.insert(
        (
            devbox.clone(),
            "/workspace/secret-side-project/src".to_string(),
        ),
        Some(unconfigured_remote_repo.clone()),
    );
    let resolved = resolve_active_session_repo(
        &controller,
        &repo_paths,
        &dir_repo_cache,
        &local,
        Some("/workspace/owo-mux"),
    );
    assert_eq!(
        resolved,
        ActiveRepoResolution::Resolved(Some(unconfigured_remote_repo.clone()))
    );

    let source = SimTicketSource::new();
    source.seed_ticket(sample_ticket(
        &unconfigured_remote_repo,
        7,
        "Auto-fetched remote repo issue",
    ))?;

    let mut records: Vec<TicketRecord> = Vec::new();
    let mut fetched_repos: HashSet<RepoSlug> = HashSet::new();
    if let ActiveRepoResolution::Resolved(Some(active_repo)) = resolved {
        if !fetched_repos.contains(&active_repo) {
            let fresh = block_on_ready(source.list_open(&active_repo))?;
            merge_repo_ticket_records(&mut records, &active_repo, fresh);
            fetched_repos.insert(active_repo.clone());
        }
        let grouped = group_tickets(
            &records,
            &controller.linked_sessions_by_ticket(),
            TicketFilter::CurrentRepo,
            Some(&active_repo),
        );
        assert_eq!(grouped.frontier.len(), 1);
        assert_eq!(grouped.frontier[0].record.number, 7);
        assert_eq!(
            grouped.frontier[0].record.repository,
            unconfigured_remote_repo
        );
    }

    let remote_no_cwd = controller.create_session(&devbox, "devbox:1".into(), None)?;
    assert_eq!(controller.active_session_id(), Some(remote_no_cwd));
    assert_eq!(
        resolve_active_session_repo(
            &controller,
            &repo_paths,
            &dir_repo_cache,
            &local,
            Some("/workspace/owo-mux"),
        ),
        ActiveRepoResolution::Resolved(None)
    );

    controller.focus_session(local_session)?;
    controller.set_session_working_directory(local_session, "/tmp".into())?;
    dir_repo_cache.insert((local.clone(), "/tmp".to_string()), None);
    assert_eq!(
        resolve_active_session_repo(
            &controller,
            &repo_paths,
            &dir_repo_cache,
            &local,
            Some("/workspace/owo-mux"),
        ),
        ActiveRepoResolution::Resolved(None)
    );
    let _ = remote_session;
    Ok(())
}

#[test]
fn ticket_filter_parses_all_five_modes_and_filters_grouped_sections() -> Result<(), CoreError> {
    assert_eq!(
        TicketFilter::parse("all"),
        Some(TicketFilter::AllWatchedRepos)
    );
    assert_eq!(
        TicketFilter::parse("current-repo"),
        Some(TicketFilter::CurrentRepo)
    );
    assert_eq!(
        TicketFilter::parse("CURRENT_REPO"),
        Some(TicketFilter::CurrentRepo)
    );
    assert_eq!(
        TicketFilter::parse("frontier"),
        Some(TicketFilter::Frontier)
    );
    assert_eq!(TicketFilter::parse("active"), Some(TicketFilter::Active));
    assert_eq!(TicketFilter::parse("blocked"), Some(TicketFilter::Blocked));
    assert_eq!(TicketFilter::parse("unknown"), None);

    assert_eq!(TicketFilter::AllWatchedRepos.as_str(), "all");
    assert_eq!(TicketFilter::CurrentRepo.as_str(), "current-repo");
    assert_eq!(TicketFilter::Frontier.as_str(), "frontier");
    assert_eq!(TicketFilter::Active.as_str(), "active");
    assert_eq!(TicketFilter::Blocked.as_str(), "blocked");

    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let mut blocked = sample_ticket(&repo, 3, "Blocked ticket");
    blocked.open_blocker_count = 1;
    let records = vec![
        sample_ticket(&repo, 1, "Frontier ticket"),
        sample_ticket(&repo, 2, "Active ticket"),
        blocked,
    ];
    let mut linked = HashMap::new();
    linked.insert(repo.ticket_id(2), SessionId::new(10));

    let frontier_only = group_tickets(&records, &linked, TicketFilter::Frontier, None);
    assert_eq!(frontier_only.frontier.len(), 1);
    assert!(frontier_only.active.is_empty());
    assert!(frontier_only.blocked.is_empty());

    let active_only = group_tickets(&records, &linked, TicketFilter::Active, None);
    assert!(active_only.frontier.is_empty());
    assert_eq!(active_only.active.len(), 1);
    assert!(active_only.blocked.is_empty());

    let blocked_only = group_tickets(&records, &linked, TicketFilter::Blocked, None);
    assert!(blocked_only.frontier.is_empty());
    assert!(blocked_only.active.is_empty());
    assert_eq!(blocked_only.blocked.len(), 1);

    Ok(())
}

#[test]
fn relative_sync_age_uses_coarse_buckets_and_exact_next_boundaries() {
    let synced_at = 10_000;

    assert_eq!(
        format_relative_sync_age(synced_at, 5_000),
        "Updated just now"
    );
    assert_eq!(
        format_relative_sync_age(synced_at, synced_at),
        "Updated just now"
    );
    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 14_999),
        "Updated just now"
    );
    assert_eq!(
        next_relative_age_boundary_ms(synced_at, synced_at + 14_999),
        synced_at + 15_000
    );

    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 15_000),
        "Updated <1m ago"
    );
    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 59_999),
        "Updated <1m ago"
    );
    assert_eq!(
        next_relative_age_boundary_ms(synced_at, synced_at + 15_000),
        synced_at + 60_000
    );

    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 60_000),
        "Updated 1m ago"
    );
    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 119_999),
        "Updated 1m ago"
    );
    assert_eq!(
        next_relative_age_boundary_ms(synced_at, synced_at + 60_000),
        synced_at + 120_000
    );

    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 59 * 60_000),
        "Updated 59m ago"
    );
    assert_eq!(
        next_relative_age_boundary_ms(synced_at, synced_at + 59 * 60_000),
        synced_at + 3_600_000
    );

    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 3_600_000),
        "Updated 1h ago"
    );
    assert_eq!(
        format_relative_sync_age(synced_at, synced_at + 2 * 3_600_000 + 5_000),
        "Updated 2h ago"
    );
    assert_eq!(
        next_relative_age_boundary_ms(synced_at, synced_at + 2 * 3_600_000 + 5_000),
        synced_at + 3 * 3_600_000
    );

    for offset in [0, 14_999, 15_000, 59_999, 60_000, 3_540_000, 3_600_000] {
        let now = synced_at + offset;
        let boundary = next_relative_age_boundary_ms(synced_at, now);
        assert!(boundary > now);
        assert_eq!(
            format_relative_sync_age(synced_at, boundary - 1),
            format_relative_sync_age(synced_at, now)
        );
        assert_ne!(
            format_relative_sync_age(synced_at, boundary),
            format_relative_sync_age(synced_at, now)
        );
    }
}

#[test]
fn ticket_sync_staleness_checks_both_sides_of_threshold() {
    assert!(is_ticket_sync_stale(
        None,
        0,
        TICKET_SYNC_STALE_THRESHOLD_MS
    ));
    assert!(!is_ticket_sync_stale(
        Some(1_000),
        1_000,
        TICKET_SYNC_STALE_THRESHOLD_MS
    ));
    assert!(!is_ticket_sync_stale(
        Some(1_000),
        1_000 + TICKET_SYNC_STALE_THRESHOLD_MS - 1,
        TICKET_SYNC_STALE_THRESHOLD_MS
    ));
    assert!(is_ticket_sync_stale(
        Some(1_000),
        1_000 + TICKET_SYNC_STALE_THRESHOLD_MS,
        TICKET_SYNC_STALE_THRESHOLD_MS
    ));
    assert!(!is_ticket_sync_stale(
        Some(5_000),
        4_000,
        TICKET_SYNC_STALE_THRESHOLD_MS
    ));
}

#[test]
fn classify_ticket_sync_error_distinguishes_rate_limit_auth_network_and_other() {
    assert_eq!(
        classify_ticket_sync_error("gh: API rate limit exceeded for user (HTTP 403)"),
        TicketSyncErrorKind::RateLimited
    );
    assert_eq!(
        classify_ticket_sync_error("HTTP 429 Too Many Requests"),
        TicketSyncErrorKind::RateLimited
    );
    assert_eq!(
        classify_ticket_sync_error("gh: You have exceeded a secondary rate limit"),
        TicketSyncErrorKind::RateLimited
    );

    assert_eq!(
        classify_ticket_sync_error("HTTP 401: Bad credentials"),
        TicketSyncErrorKind::AuthRequired
    );
    assert_eq!(
        classify_ticket_sync_error("To get started with GitHub CLI, please run: gh auth login"),
        TicketSyncErrorKind::AuthRequired
    );
    assert_eq!(
        classify_ticket_sync_error("You are not logged into any GitHub hosts"),
        TicketSyncErrorKind::AuthRequired
    );

    assert_eq!(
        classify_ticket_sync_error(
            "Post https://api.github.com: dial tcp: lookup api.github.com: no such host"
        ),
        TicketSyncErrorKind::Network
    );
    assert_eq!(
        classify_ticket_sync_error("ssh: connect to host devbox port 22: Operation timed out"),
        TicketSyncErrorKind::Network
    );
    assert_eq!(
        classify_ticket_sync_error("fatal: unable to access: Could not resolve host: github.com"),
        TicketSyncErrorKind::Network
    );
    assert_eq!(
        classify_ticket_sync_error(
            "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com"
        ),
        TicketSyncErrorKind::Network
    );
    assert_eq!(
        classify_ticket_sync_error(
            "Get https://api.github.com/repos/a/b/issues: context deadline exceeded"
        ),
        TicketSyncErrorKind::Network
    );

    assert_eq!(
        classify_ticket_sync_error("HTTP 500: Internal Server Error"),
        TicketSyncErrorKind::Other
    );
    assert_eq!(
        classify_ticket_sync_error(
            "gh list_open owner/offline-notes: HTTP 500 Internal Server Error"
        ),
        TicketSyncErrorKind::Other
    );
    assert_eq!(
        TicketSyncErrorKind::RateLimited.short_label(),
        "Rate limited"
    );
    assert_eq!(
        TicketSyncErrorKind::AuthRequired.short_label(),
        "Auth required"
    );
    assert_eq!(TicketSyncErrorKind::Network.short_label(), "Network error");
    assert_eq!(TicketSyncErrorKind::Other.short_label(), "Sync failed");
}

#[test]
fn project_tickets_status_bar_covers_syncing_healthy_idle_and_error_states() -> Result<(), CoreError>
{
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let discovering = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::DiscoveringRepos { target_count: 3 },
        last_synced_at_ms: Some(1_000),
        now_ms: 0,
        status_error: None,
        filter: TicketFilter::AllWatchedRepos,
        current_repo: Some(&repo),
        watched_repo_count: 3,
    });
    assert_eq!(discovering.tone, TicketsStatusTone::Syncing);
    assert_eq!(discovering.spinner_glyph, Some(TICKET_SPINNER_FRAMES[0]));
    assert_eq!(discovering.label, "Discovering repos…");
    assert!(!discovering.show_retry);

    let syncing_multi = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::SyncingRepos {
            completed: 1,
            total: 4,
            current_repo: Some(repo.clone()),
        },
        last_synced_at_ms: None,
        now_ms: TICKET_SPINNER_FRAME_DURATION_MS,
        status_error: Some("old error ignored while syncing"),
        filter: TicketFilter::AllWatchedRepos,
        current_repo: Some(&repo),
        watched_repo_count: 4,
    });
    assert_eq!(syncing_multi.tone, TicketsStatusTone::Syncing);
    assert_eq!(syncing_multi.spinner_glyph, Some(TICKET_SPINNER_FRAMES[1]));
    assert_eq!(syncing_multi.label, "Syncing 2/4 · owo-mux…");
    assert!(!syncing_multi.show_retry);

    let syncing_single = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::SyncingRepo { repo: repo.clone() },
        last_synced_at_ms: Some(1_000),
        now_ms: 2 * TICKET_SPINNER_FRAME_DURATION_MS,
        status_error: None,
        filter: TicketFilter::CurrentRepo,
        current_repo: Some(&repo),
        watched_repo_count: 2,
    });
    assert_eq!(syncing_single.tone, TicketsStatusTone::Syncing);
    assert_eq!(syncing_single.spinner_glyph, Some(TICKET_SPINNER_FRAMES[2]));
    assert_eq!(syncing_single.label, "Syncing owo-mux…");
    assert!(!syncing_single.show_retry);

    let healthy_all = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::Idle,
        last_synced_at_ms: Some(1_000),
        now_ms: 5_000,
        status_error: None,
        filter: TicketFilter::AllWatchedRepos,
        current_repo: Some(&repo),
        watched_repo_count: 3,
    });
    assert_eq!(healthy_all.tone, TicketsStatusTone::Healthy);
    assert_eq!(healthy_all.spinner_glyph, None);
    assert_eq!(healthy_all.label, "Updated just now · 3 repos");
    assert!(!healthy_all.show_retry);

    let healthy_single = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::Idle,
        last_synced_at_ms: Some(1_000),
        now_ms: 121_000,
        status_error: None,
        filter: TicketFilter::CurrentRepo,
        current_repo: Some(&repo),
        watched_repo_count: 3,
    });
    assert_eq!(healthy_single.tone, TicketsStatusTone::Healthy);
    assert_eq!(healthy_single.label, "Updated 2m ago · owo-mux");
    assert!(!healthy_single.show_retry);

    let failed = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::Idle,
        last_synced_at_ms: Some(1_000),
        now_ms: 5_000,
        status_error: Some("gh: API rate limit exceeded"),
        filter: TicketFilter::AllWatchedRepos,
        current_repo: Some(&repo),
        watched_repo_count: 3,
    });
    assert_eq!(
        failed.tone,
        TicketsStatusTone::Error(TicketSyncErrorKind::RateLimited)
    );
    assert_eq!(failed.spinner_glyph, None);
    assert_eq!(failed.label, "Rate limited");
    assert!(failed.show_retry);

    let never_synced = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::Idle,
        last_synced_at_ms: None,
        now_ms: 5_000,
        status_error: None,
        filter: TicketFilter::AllWatchedRepos,
        current_repo: None,
        watched_repo_count: 0,
    });
    assert_eq!(never_synced.tone, TicketsStatusTone::Idle);
    assert_eq!(never_synced.label, "No repos watched");
    assert!(!never_synced.show_retry);

    Ok(())
}

#[test]
fn tickets_next_deadline_ms_enforces_zero_occluded_wakeups_and_exact_cadences()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let syncing_phase = TicketSyncPhase::SyncingRepos {
        completed: 1,
        total: 3,
        current_repo: Some(repo),
    };

    assert_eq!(
        tickets_next_deadline_ms(false, true, &syncing_phase, Some(1_000), false, true, 1_100),
        None
    );
    assert_eq!(
        tickets_next_deadline_ms(true, false, &syncing_phase, Some(1_000), false, true, 1_100),
        None
    );
    assert_eq!(
        tickets_next_deadline_ms(
            false,
            false,
            &TicketSyncPhase::Idle,
            Some(1_000),
            false,
            true,
            1_100
        ),
        None
    );

    assert_eq!(
        tickets_next_deadline_ms(true, true, &syncing_phase, Some(1_000), false, true, 1_100),
        Some(1_250)
    );
    assert_eq!(
        tickets_next_deadline_ms(true, true, &syncing_phase, Some(1_000), false, true, 1_250),
        Some(1_500)
    );

    assert_eq!(
        tickets_next_deadline_ms(
            true,
            true,
            &TicketSyncPhase::Idle,
            Some(1_000),
            false,
            true,
            5_000
        ),
        Some(16_000)
    );
    assert_eq!(
        tickets_next_deadline_ms(
            true,
            true,
            &TicketSyncPhase::Idle,
            Some(1_000),
            false,
            true,
            245_000
        ),
        Some(1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS)
    );

    assert_eq!(
        tickets_next_deadline_ms(
            true,
            true,
            &TicketSyncPhase::Idle,
            Some(1_000),
            true,
            true,
            5_000
        ),
        None
    );
    assert_eq!(
        tickets_next_deadline_ms(true, true, &TicketSyncPhase::Idle, None, false, true, 5_000),
        None
    );

    assert!(!should_auto_refresh_visible_tickets(
        false,
        true,
        &TicketSyncPhase::Idle,
        Some(1_000),
        false,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
    ));
    assert!(!should_auto_refresh_visible_tickets(
        true,
        false,
        &TicketSyncPhase::Idle,
        Some(1_000),
        false,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
    ));
    assert!(!should_auto_refresh_visible_tickets(
        true,
        true,
        &TicketSyncPhase::Idle,
        Some(1_000),
        true,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
    ));
    assert!(!should_auto_refresh_visible_tickets(
        true,
        true,
        &TicketSyncPhase::Idle,
        Some(1_000),
        false,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS - 1,
    ));
    assert!(should_auto_refresh_visible_tickets(
        true,
        true,
        &TicketSyncPhase::Idle,
        Some(1_000),
        false,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
    ));
    assert!(!should_auto_refresh_visible_tickets(
        true,
        true,
        &TicketSyncPhase::Idle,
        None,
        false,
        true,
        1_000 + TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
    ));

    Ok(())
}

#[test]
fn kanban_projection_routes_four_columns_sorts_priorities_and_preserves_open_blockers()
-> Result<(), CoreError> {
    assert_eq!(READY_FOR_HUMAN_LABEL, "ready-for-human");
    assert_eq!(NEEDS_TRIAGE_LABEL, "needs-triage");
    assert_eq!(NEEDS_INFO_LABEL, "needs-info");

    let repo_a = RepoSlug::parse("owo-workshop/owo-mux")?;
    let repo_b = RepoSlug::parse("owo-workshop/side-repo")?;

    let mut closed_ticket = sample_ticket(&repo_a, 10, "Already closed");
    closed_ticket.is_open = false;

    let mut frontier_plain = sample_ticket(&repo_a, 11, "Plain unblocked frontier");
    frontier_plain.blocked_by_numbers = vec![10];

    let mut frontier_ready = sample_ticket(&repo_a, 12, "Ready for autonomous agent");
    frontier_ready.labels.push(READY_FOR_AGENT_LABEL.into());

    let mut active_running = sample_ticket(&repo_a, 13, "Running session ticket");
    active_running.labels.push(NEEDS_TRIAGE_LABEL.into());

    let active_stopped = sample_ticket(&repo_a, 14, "Stopped session ticket");

    let needs_human_attention = sample_ticket(&repo_a, 15, "Needs attention session");
    let needs_human_error = sample_ticket(&repo_a, 16, "Errored session");

    let mut triage_human = sample_ticket(&repo_a, 17, "Human review ticket");
    triage_human.labels.push("READY-FOR-HUMAN".into());
    triage_human.labels.push(READY_FOR_AGENT_LABEL.into());

    let mut triage_needs_triage = sample_ticket(&repo_a, 18, "Untriaged issue");
    triage_needs_triage.labels.push(NEEDS_TRIAGE_LABEL.into());

    let mut triage_needs_info = sample_ticket(&repo_b, 19, "Waiting on reporter");
    triage_needs_info.labels.push(NEEDS_INFO_LABEL.into());

    let mut blocked_fallback = sample_ticket(&repo_a, 20, "Blocked by open and closed issues");
    blocked_fallback.labels.push(NEEDS_TRIAGE_LABEL.into());
    blocked_fallback.blocked_by_numbers = vec![12, 10, 20, 11, 12];

    let mut blocked_native = sample_ticket(&repo_a, 21, "Blocked via native count");
    blocked_native.open_blocker_count = 3;

    let mut side_ready = sample_ticket(&repo_b, 2, "Side repo ready");
    side_ready.labels.push(READY_FOR_AGENT_LABEL.into());

    assert!(triage_human.needs_human_triage());
    assert!(triage_needs_triage.needs_human_triage());
    assert!(triage_needs_info.needs_human_triage());
    assert!(!frontier_ready.needs_human_triage());

    let records = vec![
        closed_ticket,
        frontier_plain,
        frontier_ready,
        active_running,
        active_stopped,
        needs_human_attention,
        needs_human_error,
        triage_human,
        triage_needs_triage,
        triage_needs_info,
        blocked_fallback,
        blocked_native,
        side_ready,
    ];

    let mut linked_sessions = HashMap::new();
    linked_sessions.insert(repo_a.ticket_id(13), SessionId::new(1));
    linked_sessions.insert(repo_a.ticket_id(14), SessionId::new(2));
    linked_sessions.insert(repo_a.ticket_id(15), SessionId::new(3));
    linked_sessions.insert(repo_a.ticket_id(16), SessionId::new(4));

    let mut session_statuses = HashMap::new();
    session_statuses.insert(SessionId::new(1), SessionStatus::Running);
    session_statuses.insert(SessionId::new(2), SessionStatus::Stopped);
    session_statuses.insert(SessionId::new(3), SessionStatus::NeedsAttention);
    session_statuses.insert(SessionId::new(4), SessionStatus::Error);

    let board: KanbanBoardColumns = project_kanban_columns(
        &records,
        &linked_sessions,
        &session_statuses,
        TicketFilter::AllWatchedRepos,
        Some(&repo_a),
    );

    let numbers = |cards: &[KanbanTicket]| -> Vec<u64> {
        cards
            .iter()
            .map(|card| card.grouped.record.number)
            .collect()
    };

    assert_eq!(numbers(&board.frontier), vec![12, 2, 11]);
    assert_eq!(numbers(&board.active), vec![13, 14]);
    assert_eq!(numbers(&board.needs_human), vec![15, 16, 17, 18, 19]);
    assert_eq!(numbers(&board.blocked), vec![20, 21]);
    assert_eq!(board.total_count(), 12);

    assert_eq!(
        board.needs_human[0].grouped.linked_session_id,
        Some(SessionId::new(3))
    );
    assert_eq!(
        board.needs_human[1].grouped.linked_session_id,
        Some(SessionId::new(4))
    );
    assert_eq!(board.needs_human[2].grouped.linked_session_id, None);
    assert_eq!(board.needs_human[0].grouped.state, TicketState::Active);
    assert_eq!(board.needs_human[2].grouped.state, TicketState::Frontier);

    assert_eq!(board.blocked[0].grouped.active_blocker_count, 2);
    assert_eq!(board.blocked[0].open_blocker_numbers, vec![11, 12]);
    assert_eq!(board.blocked[1].grouped.active_blocker_count, 3);
    assert!(board.blocked[1].open_blocker_numbers.is_empty());

    let current_only = project_kanban_columns(
        &records,
        &linked_sessions,
        &session_statuses,
        TicketFilter::CurrentRepo,
        Some(&repo_a),
    );
    assert_eq!(numbers(&current_only.frontier), vec![12, 11]);
    assert_eq!(numbers(&current_only.needs_human), vec![15, 16, 17, 18]);
    assert_eq!(current_only.total_count(), 10);

    let missing_current_repo = project_kanban_columns(
        &records,
        &linked_sessions,
        &session_statuses,
        TicketFilter::CurrentRepo,
        None,
    );
    assert_eq!(missing_current_repo.total_count(), 0);

    let drawer_grouped = group_tickets(
        &records,
        &linked_sessions,
        TicketFilter::AllWatchedRepos,
        Some(&repo_a),
    );
    assert_eq!(drawer_grouped.active.len(), 4);
    assert_eq!(drawer_grouped.blocked.len(), 2);
    assert_eq!(drawer_grouped.frontier.len(), 6);
    Ok(())
}

#[test]
fn ticket_display_title_trims_and_falls_back_to_ticket_number() -> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let normal = sample_ticket(&repo, 136, "  Tickets header cleanup  ");
    assert_eq!(normal.display_title(), "Tickets header cleanup");

    let empty = sample_ticket(&repo, 136, "");
    assert_eq!(empty.display_title(), "Ticket #136");

    let whitespace_only = sample_ticket(&repo, 42, " \t\r\n ");
    assert_eq!(whitespace_only.display_title(), "Ticket #42");
    Ok(())
}

#[test]
fn build_ticket_dispatch_prompt_sanitizes_control_chars_and_handles_missing_title_or_unsafe_url()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let mut dirty = sample_ticket(&repo, 136, "Build:\nTickets\r\tmodal\x1b[31m  cleanup");
    dirty.url = "https://github.com/owo-workshop/owo-mux/issues/136\n".to_string();

    let prompt = build_ticket_dispatch_prompt(&dirty);
    assert!(!prompt.chars().any(char::is_control));
    assert!(prompt.contains("#136"));
    assert!(prompt.contains("Build: Tickets modal [31m cleanup"));
    assert!(prompt.contains("/ticket-runbook"));
    assert!(prompt.contains("sub-agent"));
    assert!(prompt.contains("https://github.com/owo-workshop/owo-mux/issues/136"));

    let mut untitled_unsafe = sample_ticket(&repo, 99, "   ");
    untitled_unsafe.url = "javascript:alert(1)".to_string();
    let fallback_prompt = build_ticket_dispatch_prompt(&untitled_unsafe);
    assert!(!fallback_prompt.chars().any(char::is_control));
    assert!(fallback_prompt.contains("#99"));
    assert!(fallback_prompt.contains("Ticket #99"));
    assert!(fallback_prompt.contains("/ticket-runbook"));
    assert!(!fallback_prompt.contains("javascript:"));
    assert!(fallback_prompt.contains("owo-workshop/owo-mux"));
    Ok(())
}

#[test]
fn parse_runbook_step_label_parses_canonical_custom_and_rejects_invalid_labels() {
    assert_eq!(RUNBOOK_TOTAL_STEPS, 13);

    let step1 = parse_runbook_step_label("runbook:01-plan");
    assert_eq!(
        step1,
        Some(RunbookStepProgress {
            step_number: 1,
            total_steps: Some(13),
            step_name: "Plan".to_string(),
            raw_label: "runbook:01-plan".to_string(),
        })
    );
    assert_eq!(
        step1
            .as_ref()
            .map(RunbookStepProgress::pill_label)
            .as_deref(),
        Some("Step 1/13 · Plan")
    );
    assert_eq!(
        step1
            .as_ref()
            .and_then(RunbookStepProgress::progress_fraction),
        Some(1.0 / 13.0)
    );

    let step7 = parse_runbook_step_label("RUNBOOK:07-pr");
    assert_eq!(
        step7,
        Some(RunbookStepProgress {
            step_number: 7,
            total_steps: Some(13),
            step_name: "PR".to_string(),
            raw_label: "RUNBOOK:07-pr".to_string(),
        })
    );
    assert_eq!(
        step7
            .as_ref()
            .map(RunbookStepProgress::pill_label)
            .as_deref(),
        Some("Step 7/13 · PR")
    );

    let step8 = parse_runbook_step_label("runbook:08-sign-off");
    assert_eq!(
        step8,
        Some(RunbookStepProgress {
            step_number: 8,
            total_steps: Some(13),
            step_name: "Sign Off".to_string(),
            raw_label: "runbook:08-sign-off".to_string(),
        })
    );

    let step13 = parse_runbook_step_label("runbook:13-human-review");
    assert_eq!(
        step13,
        Some(RunbookStepProgress {
            step_number: 13,
            total_steps: Some(13),
            step_name: "Human Review".to_string(),
            raw_label: "runbook:13-human-review".to_string(),
        })
    );
    assert_eq!(
        step13
            .as_ref()
            .and_then(RunbookStepProgress::progress_fraction),
        Some(1.0)
    );

    let bare_step = parse_runbook_step_label("runbook:04");
    assert_eq!(
        bare_step,
        Some(RunbookStepProgress {
            step_number: 4,
            total_steps: Some(13),
            step_name: "Reviews".to_string(),
            raw_label: "runbook:04".to_string(),
        })
    );

    let custom_high = parse_runbook_step_label("runbook:14-post-release");
    assert_eq!(
        custom_high,
        Some(RunbookStepProgress {
            step_number: 14,
            total_steps: None,
            step_name: "Post Release".to_string(),
            raw_label: "runbook:14-post-release".to_string(),
        })
    );
    assert_eq!(
        custom_high
            .as_ref()
            .map(RunbookStepProgress::pill_label)
            .as_deref(),
        Some("Step 14 · Post Release")
    );
    assert_eq!(
        custom_high
            .as_ref()
            .and_then(RunbookStepProgress::progress_fraction),
        None
    );

    let custom_workflow = parse_runbook_step_label("runbook:02-qa-gate");
    assert_eq!(
        custom_workflow,
        Some(RunbookStepProgress {
            step_number: 2,
            total_steps: None,
            step_name: "Qa Gate".to_string(),
            raw_label: "runbook:02-qa-gate".to_string(),
        })
    );
    assert_eq!(
        custom_workflow
            .as_ref()
            .map(RunbookStepProgress::pill_label)
            .as_deref(),
        Some("Step 2 · Qa Gate")
    );

    for invalid in [
        "",
        "ready-for-agent",
        "runbook:",
        "runbook:00-zero",
        "runbook:0-zero",
        "runbook:256-overflow",
        "runbook:abc-plan",
        "runbook:03-",
        "runbook:03---",
        "runbook:03implement",
        "runbook:14",
        "not-runbook:03-implement",
        "type: 🐛 bug",
        "area: — em-dash",
    ] {
        assert_eq!(
            parse_runbook_step_label(invalid),
            None,
            "expected None for {invalid:?}"
        );
    }
}

#[test]
fn runbook_progress_and_popover_are_opt_in_and_infer_rollout_checklists() -> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let mut unlabeled_with_checklist = sample_ticket(&repo, 200, "No runbook label");
    unlabeled_with_checklist.labels = vec![READY_FOR_AGENT_LABEL.to_string()];
    unlabeled_with_checklist.body =
        "## Rollout\n- [x] 1. Research and plan\n- [ ] 2. Workspace\n".to_string();
    assert_eq!(unlabeled_with_checklist.runbook_step_progress(), None);
    assert_eq!(
        project_runbook_progress_popover(&unlabeled_with_checklist),
        None
    );

    let mut standard_no_checklist = sample_ticket(&repo, 201, "Standard 13-step");
    standard_no_checklist.labels = vec!["runbook:03-implement".to_string()];
    standard_no_checklist.body =
        "## Acceptance Criteria\n- [ ] Unrelated box A\n- [x] Unrelated box B\n".to_string();
    let standard_view: RunbookProgressPopoverView =
        project_runbook_progress_popover(&standard_no_checklist)
            .ok_or_else(|| CoreError::backend("test", "expected standard popover view"))?;
    assert_eq!(
        standard_view.progress,
        RunbookStepProgress {
            step_number: 3,
            total_steps: Some(13),
            step_name: "Implement".to_string(),
            raw_label: "runbook:03-implement".to_string(),
        }
    );
    assert!(!standard_view.from_checklist);
    assert_eq!(standard_view.steps.len(), 13);
    assert_eq!(standard_view.completed_count, 2);
    assert_eq!(
        standard_view.steps[0],
        RunbookPopoverStep {
            step_number: 1,
            label: "Plan".to_string(),
            status: RunbookStepStatus::Completed,
        }
    );
    assert_eq!(
        standard_view.steps[2],
        RunbookPopoverStep {
            step_number: 3,
            label: "Implement".to_string(),
            status: RunbookStepStatus::Current,
        }
    );
    assert_eq!(
        standard_view.steps[12],
        RunbookPopoverStep {
            step_number: 13,
            label: "Human Review".to_string(),
            status: RunbookStepStatus::Remaining,
        }
    );

    let mut checklist_ticket = sample_ticket(&repo, 202, "Custom 5-step with rollout checklist");
    checklist_ticket.labels = vec!["runbook:03-verify".to_string()];
    checklist_ticket.body = concat!(
        "## Summary\n- [ ] Ignore summary task\n\n",
        "## Rollout\n",
        "- [x] 1. Spec\n",
        "- [X] 2. Build\n",
        "- [ ] 3. Verify\n",
        "- [-] 4. Canary (n/a: local only)\n",
        "- [ ] 5. Ship\n\n",
        "## Notes\n- [ ] Ignore notes task\n",
    )
    .to_string();
    assert_eq!(
        parse_runbook_rollout_checklist(&checklist_ticket.body).len(),
        5
    );
    assert_eq!(
        checklist_ticket.runbook_step_progress(),
        Some(RunbookStepProgress {
            step_number: 3,
            total_steps: Some(5),
            step_name: "Verify".to_string(),
            raw_label: "runbook:03-verify".to_string(),
        })
    );
    let checklist_view = project_runbook_progress_popover(&checklist_ticket)
        .ok_or_else(|| CoreError::backend("test", "expected checklist popover view"))?;
    assert!(checklist_view.from_checklist);
    assert_eq!(checklist_view.completed_count, 2);
    assert_eq!(checklist_view.steps.len(), 5);
    assert_eq!(checklist_view.steps[0].status, RunbookStepStatus::Completed);
    assert_eq!(checklist_view.steps[0].label, "Spec");
    assert_eq!(checklist_view.steps[1].status, RunbookStepStatus::Completed);
    assert_eq!(checklist_view.steps[2].status, RunbookStepStatus::Current);
    assert_eq!(checklist_view.steps[2].label, "Verify");
    assert_eq!(checklist_view.steps[3].status, RunbookStepStatus::Skipped);
    assert_eq!(checklist_view.steps[4].status, RunbookStepStatus::Remaining);

    let mut custom_no_checklist = sample_ticket(&repo, 203, "Custom step without checklist");
    custom_no_checklist.labels = vec!["runbook:15-release".to_string()];
    let custom_view = project_runbook_progress_popover(&custom_no_checklist)
        .ok_or_else(|| CoreError::backend("test", "expected custom popover view"))?;
    assert_eq!(custom_view.progress.total_steps, None);
    assert!(!custom_view.from_checklist);
    assert_eq!(custom_view.steps.len(), 15);
    assert_eq!(custom_view.completed_count, 14);
    assert_eq!(custom_view.steps[14].step_number, 15);
    assert_eq!(custom_view.steps[14].label, "Release");
    assert_eq!(custom_view.steps[14].status, RunbookStepStatus::Current);
    assert_eq!(custom_view.progress_fraction(), None);

    assert_eq!(checklist_view.progress_fraction(), Some(2.0 / 5.0));

    let mut edge_case_ticket = sample_ticket(&repo, 204, "Checklist edge cases");
    edge_case_ticket.labels = vec![
        "runbook:03-implement".to_string(),
        "runbook:03-wip".to_string(),
    ];
    edge_case_ticket.body = concat!(
        "Run ```cargo test``` before merging.\n",
        "```markdown\n",
        "~~~\n",
        "## Rollout\n",
        "- [x] 99. Fake item inside code fence\n",
        "```\n",
        "## Rollout\n",
        "- [x] Step 1 - Plan\n",
        "  - [x] Nested sub-task ignored\n",
        "- [x] 64-bit binary smoke test\n",
        "- [ ] Step 3 - Implement\n",
        "- [ ] 1.5x scaling verification\n",
        "- [ ] 3 — Duplicate step 3 stays remaining\n",
    )
    .to_string();

    let edge_view = project_runbook_progress_popover(&edge_case_ticket)
        .ok_or_else(|| CoreError::backend("test", "expected edge-case popover view"))?;
    assert_eq!(edge_view.progress.raw_label, "runbook:03-implement");
    assert_eq!(edge_view.steps.len(), 5);
    assert_eq!(edge_view.steps[0].step_number, 1);
    assert_eq!(edge_view.steps[0].label, "Plan");
    assert_eq!(edge_view.steps[1].step_number, 2);
    assert_eq!(edge_view.steps[1].label, "64-bit binary smoke test");
    assert_eq!(edge_view.steps[2].step_number, 3);
    assert_eq!(edge_view.steps[2].label, "Implement");
    assert_eq!(edge_view.steps[2].status, RunbookStepStatus::Current);
    assert_eq!(edge_view.steps[3].step_number, 4);
    assert_eq!(edge_view.steps[3].label, "1.5x scaling verification");
    assert_eq!(edge_view.steps[4].step_number, 3);
    assert_eq!(edge_view.steps[4].label, "Duplicate step 3 stays remaining");
    assert_eq!(edge_view.steps[4].status, RunbookStepStatus::Remaining);
    assert_eq!(
        edge_view
            .steps
            .iter()
            .filter(|s| s.status == RunbookStepStatus::Current)
            .count(),
        1
    );
    Ok(())
}

#[test]
fn project_ticket_status_bar_covers_runbook_triage_blockers_sub_issues_sessions_and_closed()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let mut ready_record = sample_ticket(&repo, 136, "Detail modal");
    ready_record.labels = vec![
        READY_FOR_AGENT_LABEL.to_string(),
        "runbook:03-implement".to_string(),
        "runbook:07-pr".to_string(),
    ];
    ready_record.sub_issue_total = 4;
    ready_record.sub_issue_completed = 3;
    ready_record.updated_at = Some("2026-12-02T17:15:30Z".to_string());

    let ready_view: TicketStatusBarView = project_ticket_status_bar(&ready_record, None, &[]);
    assert_eq!(ready_view.stage_tone, TicketStageTone::Ready);
    assert_eq!(ready_view.stage_label, "Ready for Agent");
    assert_eq!(
        ready_view.runbook_step,
        Some(RunbookStepProgress {
            step_number: 7,
            total_steps: Some(13),
            step_name: "PR".to_string(),
            raw_label: "runbook:07-pr".to_string(),
        })
    );
    assert_eq!(
        ready_view.sub_issues,
        Some(SubIssueProgress {
            completed: 3,
            total: 4,
            progress_fraction: 0.75,
        })
    );
    assert_eq!(
        ready_view.updated_summary.as_deref(),
        Some("Updated 2026-12-02 17:15 UTC")
    );

    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let session_id = controller.create_session(&HostId::new("local"), "Driver".into(), None)?;
    let running_session = controller
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    let active_view = project_ticket_status_bar(&ready_record, Some(running_session), &[]);
    assert_eq!(active_view.stage_tone, TicketStageTone::Active);
    assert_eq!(active_view.stage_label, "Active · Running");

    controller.set_session_status(session_id, SessionStatus::NeedsAttention)?;
    let attn_session = controller
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    let attn_view = project_ticket_status_bar(&ready_record, Some(attn_session), &[]);
    assert_eq!(attn_view.stage_tone, TicketStageTone::Attention);
    assert_eq!(attn_view.stage_label, "Needs Attention");

    controller.set_session_status(session_id, SessionStatus::Error)?;
    let err_session = controller
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    let err_view = project_ticket_status_bar(&ready_record, Some(err_session), &[]);
    assert_eq!(err_view.stage_tone, TicketStageTone::Error);
    assert_eq!(err_view.stage_label, "Session Error");

    let mut blocked = sample_ticket(&repo, 137, "Blocked work");
    blocked.open_blocker_count = 2;
    let blocked_view = project_ticket_status_bar(&blocked, None, &[]);
    assert_eq!(blocked_view.stage_tone, TicketStageTone::Blocked);
    assert_eq!(blocked_view.stage_label, "Blocked (2)");
    assert_eq!(blocked_view.active_blocker_count, 2);

    let mut human = sample_ticket(&repo, 138, "Human signoff");
    human.labels = vec![READY_FOR_HUMAN_LABEL.to_string()];
    let human_view = project_ticket_status_bar(&human, None, &[]);
    assert_eq!(human_view.stage_tone, TicketStageTone::Attention);
    assert_eq!(human_view.stage_label, "Ready for Human");

    let mut triage = sample_ticket(&repo, 139, "Needs triage");
    triage.labels = vec![NEEDS_TRIAGE_LABEL.to_string()];
    assert_eq!(
        project_ticket_status_bar(&triage, None, &[]).stage_label,
        "Needs Triage"
    );

    let mut info = sample_ticket(&repo, 140, "Needs info");
    info.labels = vec![NEEDS_INFO_LABEL.to_string()];
    assert_eq!(
        project_ticket_status_bar(&info, None, &[]).stage_label,
        "Needs Info"
    );

    let plain = sample_ticket(&repo, 141, "Plain open issue");
    let plain_view = project_ticket_status_bar(&plain, None, &[]);
    assert_eq!(plain_view.stage_tone, TicketStageTone::Open);
    assert_eq!(plain_view.stage_label, "Frontier");
    assert_eq!(plain_view.runbook_step, None);
    assert_eq!(plain_view.sub_issues, None);
    assert_eq!(plain_view.updated_summary, None);

    let mut closed = sample_ticket(&repo, 142, "Already done");
    closed.is_open = false;
    let closed_view = project_ticket_status_bar(&closed, Some(err_session), &[]);
    assert_eq!(closed_view.stage_tone, TicketStageTone::Closed);
    assert_eq!(closed_view.stage_label, "Closed");
    Ok(())
}

#[test]
fn project_ticket_status_bar_filters_closed_fallback_blockers_and_handles_non_ascii_updated_at()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let mut closed_blocker = sample_ticket(&repo, 12, "Completed blocker");
    closed_blocker.is_open = false;
    let open_blocker = sample_ticket(&repo, 13, "Still open blocker");

    let mut frontier_with_closed_ref = sample_ticket(&repo, 20, "Unblocked now");
    frontier_with_closed_ref.blocked_by_numbers = vec![12, 12, 20];
    frontier_with_closed_ref.updated_at = Some("1234567890Tab🐛".to_string());

    let records_only_closed = vec![closed_blocker.clone(), frontier_with_closed_ref.clone()];
    let frontier_view =
        project_ticket_status_bar(&frontier_with_closed_ref, None, &records_only_closed);
    assert_eq!(frontier_view.stage_tone, TicketStageTone::Open);
    assert_eq!(frontier_view.stage_label, "Frontier");
    assert_eq!(frontier_view.active_blocker_count, 0);
    assert!(frontier_view.open_blocker_numbers.is_empty());
    assert_eq!(
        frontier_view.updated_summary.as_deref(),
        Some("Updated 1234567890Tab🐛")
    );

    let mut mixed_blockers = sample_ticket(&repo, 21, "Blocked by open #13");
    mixed_blockers.blocked_by_numbers = vec![12, 13, 13, 21];
    let records_with_open = vec![closed_blocker, open_blocker, mixed_blockers.clone()];
    let blocked_view = project_ticket_status_bar(&mixed_blockers, None, &records_with_open);
    assert_eq!(blocked_view.stage_tone, TicketStageTone::Blocked);
    assert_eq!(blocked_view.stage_label, "Blocked (1)");
    assert_eq!(blocked_view.active_blocker_count, 1);
    assert_eq!(blocked_view.open_blocker_numbers, vec![13]);
    Ok(())
}

#[test]
fn runbook_in_progress_predicate_handles_steps_labels_and_human_triage_precedence()
-> Result<(), CoreError> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

    let mut step1 = sample_ticket(&repo, 1, "Plan step");
    step1.labels = vec!["runbook:01-plan".into()];
    assert!(step1.is_runbook_in_progress());

    let mut step7 = sample_ticket(&repo, 7, "PR step");
    step7.labels = vec![READY_FOR_AGENT_LABEL.into(), "runbook:07-pr".into()];
    assert!(step7.is_runbook_in_progress());

    let mut step12 = sample_ticket(&repo, 12, "Comment cleanup step");
    step12.labels = vec!["runbook:12-comment-cleanup".into()];
    assert!(step12.is_runbook_in_progress());

    let mut step13_human = sample_ticket(&repo, 13, "Human review");
    step13_human.labels = vec![
        READY_FOR_HUMAN_LABEL.into(),
        "runbook:13-human-review".into(),
    ];
    assert!(!step13_human.is_runbook_in_progress());

    let mut step13_plain = sample_ticket(&repo, 14, "Step 13 without triage label");
    step13_plain.labels = vec!["runbook:13-human-review".into()];
    assert!(!step13_plain.is_runbook_in_progress());

    let mut step14_custom = sample_ticket(&repo, 15, "Custom step above 12");
    step14_custom.labels = vec!["runbook:14-post-release".into()];
    assert!(!step14_custom.is_runbook_in_progress());

    let mut multi_to_13 = sample_ticket(&repo, 16, "Highest step is 13");
    multi_to_13.labels = vec!["runbook:07-pr".into(), "runbook:13-human-review".into()];
    assert!(!multi_to_13.is_runbook_in_progress());

    let mut in_progress_label = sample_ticket(&repo, 17, "Explicit in-progress");
    in_progress_label.labels = vec!["IN-PROGRESS".into()];
    assert!(in_progress_label.is_runbook_in_progress());

    let mut status_in_progress = sample_ticket(&repo, 18, "Namespaced in-progress");
    status_in_progress.labels = vec!["Status:In-Progress".into()];
    assert!(status_in_progress.is_runbook_in_progress());

    let mut step7_triage = sample_ticket(&repo, 19, "Runbook paused for triage");
    step7_triage.labels = vec!["runbook:07-pr".into(), NEEDS_TRIAGE_LABEL.into()];
    assert!(!step7_triage.is_runbook_in_progress());

    let mut in_progress_info = sample_ticket(&repo, 20, "In-progress waiting on info");
    in_progress_info.labels = vec!["in-progress".into(), NEEDS_INFO_LABEL.into()];
    assert!(!in_progress_info.is_runbook_in_progress());

    let mut ready_only = sample_ticket(&repo, 21, "Ready for agent only");
    ready_only.labels = vec![READY_FOR_AGENT_LABEL.into()];
    assert!(!ready_only.is_runbook_in_progress());

    Ok(())
}

#[test]
fn drawer_and_kanban_classify_active_runbook_steps_respect_blockers_and_sort_linked_first()
-> Result<(), CoreError> {
    let repo_a = RepoSlug::parse("owo-workshop/owo-mux")?;
    let repo_b = RepoSlug::parse("owo-workshop/side-repo")?;

    let mut runbook_pr = sample_ticket(&repo_a, 5, "Unlinked runbook step 7");
    runbook_pr.labels = vec![READY_FOR_AGENT_LABEL.into(), "runbook:07-pr".into()];

    let mut explicit_in_progress = sample_ticket(&repo_b, 2, "Unlinked explicit in-progress");
    explicit_in_progress.labels = vec!["in-progress".into()];

    let mut status_in_progress = sample_ticket(&repo_a, 8, "Unlinked status:in-progress");
    status_in_progress.labels = vec!["Status:In-Progress".into()];

    let linked_later_number = sample_ticket(&repo_a, 20, "Linked live session higher number");
    let linked_other_repo = sample_ticket(&repo_b, 10, "Linked live session side repo");

    let mut human_review = sample_ticket(&repo_a, 30, "Step 13 awaiting human review");
    human_review.labels = vec![
        "runbook:13-human-review".into(),
        READY_FOR_HUMAN_LABEL.into(),
    ];

    let mut blocked_runbook = sample_ticket(&repo_a, 31, "Blocked even with runbook step 3");
    blocked_runbook.labels = vec!["runbook:03-implement".into()];
    blocked_runbook.blocked_by_numbers = vec![40];

    let mut blocked_linked_runbook = sample_ticket(
        &repo_a,
        32,
        "Blocked with runbook but linked to live session",
    );
    blocked_linked_runbook.labels = vec!["runbook:03-implement".into()];
    blocked_linked_runbook.blocked_by_numbers = vec![40];

    let mut ready_frontier = sample_ticket(&repo_a, 40, "Unlinked ready-for-agent frontier");
    ready_frontier.labels = vec![READY_FOR_AGENT_LABEL.into()];

    let records = vec![
        runbook_pr,
        explicit_in_progress,
        status_in_progress,
        linked_later_number,
        linked_other_repo,
        human_review,
        blocked_runbook,
        blocked_linked_runbook,
        ready_frontier,
    ];

    let mut linked_sessions = HashMap::new();
    linked_sessions.insert(repo_a.ticket_id(20), SessionId::new(1));
    linked_sessions.insert(repo_b.ticket_id(10), SessionId::new(2));
    linked_sessions.insert(repo_a.ticket_id(32), SessionId::new(3));

    let mut session_statuses = HashMap::new();
    session_statuses.insert(SessionId::new(1), SessionStatus::Running);
    session_statuses.insert(SessionId::new(2), SessionStatus::Stopped);
    session_statuses.insert(SessionId::new(3), SessionStatus::Running);

    let drawer = group_tickets(
        &records,
        &linked_sessions,
        TicketFilter::AllWatchedRepos,
        Some(&repo_a),
    );
    let drawer_active: Vec<(String, u64, Option<SessionId>, TicketState, u32)> = drawer
        .active
        .iter()
        .map(|item| {
            (
                item.record.repository.name().to_string(),
                item.record.number,
                item.linked_session_id,
                item.state,
                item.active_blocker_count,
            )
        })
        .collect();
    assert_eq!(
        drawer_active,
        vec![
            (
                "owo-mux".to_string(),
                20,
                Some(SessionId::new(1)),
                TicketState::Active,
                0,
            ),
            (
                "owo-mux".to_string(),
                32,
                Some(SessionId::new(3)),
                TicketState::Active,
                1,
            ),
            (
                "side-repo".to_string(),
                10,
                Some(SessionId::new(2)),
                TicketState::Active,
                0,
            ),
            ("owo-mux".to_string(), 5, None, TicketState::Active, 0),
            ("owo-mux".to_string(), 8, None, TicketState::Active, 0),
            ("side-repo".to_string(), 2, None, TicketState::Active, 0),
        ]
    );
    let drawer_blocked: Vec<u64> = drawer.blocked.iter().map(|t| t.record.number).collect();
    assert_eq!(drawer_blocked, vec![31]);
    let drawer_frontier: Vec<u64> = drawer.frontier.iter().map(|t| t.record.number).collect();
    assert_eq!(drawer_frontier, vec![40, 30]);

    let drawer_active_filter = group_tickets(
        &records,
        &linked_sessions,
        TicketFilter::Active,
        Some(&repo_a),
    );
    assert_eq!(drawer_active_filter.active.len(), 6);
    assert!(drawer_active_filter.frontier.is_empty());
    assert!(drawer_active_filter.blocked.is_empty());

    let kanban = project_kanban_columns(
        &records,
        &linked_sessions,
        &session_statuses,
        TicketFilter::AllWatchedRepos,
        Some(&repo_a),
    );
    let kanban_active: Vec<(String, u64, Option<SessionId>, TicketState, u32)> = kanban
        .active
        .iter()
        .map(|card| {
            (
                card.grouped.record.repository.name().to_string(),
                card.grouped.record.number,
                card.grouped.linked_session_id,
                card.grouped.state,
                card.grouped.active_blocker_count,
            )
        })
        .collect();
    assert_eq!(kanban_active, drawer_active);
    let kanban_needs_human: Vec<u64> = kanban
        .needs_human
        .iter()
        .map(|card| card.grouped.record.number)
        .collect();
    assert_eq!(kanban_needs_human, vec![30]);
    let kanban_blocked: Vec<u64> = kanban
        .blocked
        .iter()
        .map(|card| card.grouped.record.number)
        .collect();
    assert_eq!(kanban_blocked, vec![31]);
    let kanban_frontier: Vec<u64> = kanban
        .frontier
        .iter()
        .map(|card| card.grouped.record.number)
        .collect();
    assert_eq!(kanban_frontier, vec![40]);

    Ok(())
}

#[test]
fn parse_tickets_config_accepts_root_schema_version_1() -> Result<(), Box<dyn std::error::Error>> {
    let toml = r#"schema_version = 1

[tickets]
watched_repos = ["OwO-Workshop/owo-mux"]

[dispatch]
default_host = "local"
default_agent = "claude"

[repos]
"OwO-Workshop/owo-mux" = "/Volumes/Data/Office/OwO/owo-mux"

[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"
"#;

    let parsed = parse_tickets_config(toml)?;
    assert_eq!(
        parsed.watched_repos,
        vec![RepoSlug::parse("OwO-Workshop/owo-mux")?]
    );
    assert_eq!(parsed.default_host, HostId::new("local"));
    assert_eq!(parsed.default_agent, "claude");
    assert_eq!(
        parsed
            .repo_paths
            .get(&RepoSlug::parse("OwO-Workshop/owo-mux")?)
            .map(String::as_str),
        Some("/Volumes/Data/Office/OwO/owo-mux")
    );

    Ok(())
}

#[test]
fn parse_tickets_config_parses_and_validates_dispatch_helper_effort()
-> Result<(), Box<dyn std::error::Error>> {
    let valid = r#"
[dispatch]
helper_agent = "agy"
helper_model = "gemini-4-neon-low"
helper_effort = "low"
"#;
    let parsed = parse_tickets_config(valid)?;
    assert_eq!(parsed.helper_agent.as_deref(), Some("agy"));
    assert_eq!(parsed.helper_model.as_deref(), Some("gemini-4-neon-low"));
    assert_eq!(parsed.helper_effort.as_deref(), Some("low"));

    assert!(parse_tickets_config("[dispatch]\nhelper_effort = \"\"\n").is_err());
    assert!(parse_tickets_config("[dispatch]\nhelper_effort = \"--low\"\n").is_err());
    assert!(parse_tickets_config("[dispatch]\nhelper_effort = \"very low\"\n").is_err());
    Ok(())
}

#[test]
fn collect_unprobed_session_dirs_discovers_non_active_and_remote_sessions_and_skips_cached_or_in_flight()
-> Result<(), CoreError> {
    let local_host = HostId::new("local");
    let remote_host = HostId::new("devbox");
    let mut controller = CockpitController::new(Host::local(local_host.clone(), "Local"));
    controller.register_host(Host::remote_ssh(
        remote_host.clone(),
        "Dev Box",
        "devbox",
    ))?;

    let active_cached = controller.create_session(
        &local_host,
        "active-alpha".into(),
        Some("/workspace/alpha".into()),
    )?;
    let _non_active_local = controller.create_session(
        &local_host,
        "bg-beta".into(),
        Some("/workspace/beta".into()),
    )?;
    let _remote_one = controller.create_session(
        &remote_host,
        "remote-gamma-1".into(),
        Some("/srv/workspace/gamma".into()),
    )?;
    let _remote_dup = controller.create_session(
        &remote_host,
        "remote-gamma-2".into(),
        Some("/srv/workspace/gamma".into()),
    )?;
    let _in_flight_sess = controller.create_session(
        &local_host,
        "in-flight".into(),
        Some("/workspace/in-flight".into()),
    )?;
    let _configured_sess = controller.create_session(
        &local_host,
        "configured".into(),
        Some("/workspace/configured".into()),
    )?;
    let _no_cwd = controller.create_session(&remote_host, "pending-cwd".into(), None)?;
    controller.focus_session(active_cached)?;

    let mut repo_paths = BTreeMap::new();
    repo_paths.insert(
        RepoSlug::parse("example/configured")?,
        "/workspace/configured".to_string(),
    );
    let mut dir_repo_cache = HashMap::new();
    dir_repo_cache.insert(
        (local_host.clone(), "/workspace/alpha".to_string()),
        Some(RepoSlug::parse("example/alpha")?),
    );
    let mut in_flight_dir_lookups = HashSet::new();
    in_flight_dir_lookups.insert((local_host.clone(), "/workspace/in-flight".to_string()));

    let unprobed = collect_unprobed_session_dirs(
        &controller,
        &repo_paths,
        &dir_repo_cache,
        &in_flight_dir_lookups,
    );
    assert_eq!(
        unprobed,
        vec![
            (local_host, "/workspace/beta".to_string()),
            (remote_host, "/srv/workspace/gamma".to_string()),
        ]
    );
    Ok(())
}

#[test]
fn should_auto_refresh_stale_tickets_unblocks_when_discovery_targets_exist_without_watched_repos() {
    let base = StaleTicketsAutoRefreshInput {
        window_is_active: true,
        tickets_visible: true,
        refresh_in_flight: false,
        has_in_flight_repo_fetches: false,
        has_status_error: false,
        has_watched_repos: false,
        has_discovery_targets: true,
        effective_filter: TicketFilter::AllWatchedRepos,
        has_current_repo: false,
        last_synced_at_ms: None,
        now_ms: 5_000,
    };
    assert!(should_auto_refresh_stale_tickets(&base));
    assert!(!should_auto_refresh_stale_tickets(
        &StaleTicketsAutoRefreshInput {
            has_discovery_targets: false,
            ..base
        }
    ));
    assert!(!should_auto_refresh_stale_tickets(
        &StaleTicketsAutoRefreshInput {
            has_status_error: true,
            ..base
        }
    ));
    assert!(!should_auto_refresh_stale_tickets(
        &StaleTicketsAutoRefreshInput {
            has_watched_repos: true,
            effective_filter: TicketFilter::CurrentRepo,
            has_current_repo: false,
            ..base
        }
    ));
    assert!(!should_auto_refresh_stale_tickets(
        &StaleTicketsAutoRefreshInput {
            has_watched_repos: true,
            last_synced_at_ms: Some(1_000),
            now_ms: 1_000 + TICKET_SYNC_STALE_THRESHOLD_MS - 1,
            ..base
        }
    ));
    assert!(should_auto_refresh_stale_tickets(
        &StaleTicketsAutoRefreshInput {
            has_watched_repos: true,
            last_synced_at_ms: Some(1_000),
            now_ms: 1_000 + TICKET_SYNC_STALE_THRESHOLD_MS,
            ..base
        }
    ));
}

#[test]
fn is_tickets_drawer_visible_gates_panel_on_active_context_override_while_preserving_kanban() {
    assert!(is_tickets_drawer_visible(true, true, false));
    assert!(!is_tickets_drawer_visible(true, false, false));
    assert!(!is_tickets_drawer_visible(false, true, false));
    assert!(is_tickets_drawer_visible(true, false, true));
    assert!(is_tickets_drawer_visible(false, false, true));
}
