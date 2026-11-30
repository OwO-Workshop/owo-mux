#![cfg(feature = "sim")]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use code_buddy_core::{
    CockpitController, CoreError, DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST, DispatchRequest,
    Host, HostId, READY_FOR_AGENT_LABEL, RepoSlug, SessionId, SimTicketSource, TicketFilter,
    TicketId, TicketRecord, TicketSource, TicketState, WORKTREE_SETUP_HOOK_RELATIVE_PATH,
    build_agent_invocation, extract_fallback_blockers, extract_fallback_parent, group_tickets,
    merge_watched_repos, parse_github_remote_url, parse_tickets_config, plan_worktree_dispatch,
    slugify_issue_title,
};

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
    }
}

#[test]
fn repo_slug_validates_owner_and_name_boundaries() -> Result<(), CoreError> {
    let valid = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    assert_eq!(valid.owner(), "constdecimalserrno");
    assert_eq!(valid.name(), "code-buddy");
    assert_eq!(valid.full_name(), "constdecimalserrno/code-buddy");
    assert_eq!(
        valid.ticket_id(15),
        TicketId::new("constdecimalserrno/code-buddy#15")
    );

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

#[test]
fn sim_ticket_source_lists_gets_claims_comments_and_injects_errors() -> Result<(), CoreError> {
    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    let other_repo = RepoSlug::parse("constdecimalserrno/other-repo")?;
    let source = SimTicketSource::new();

    let mut closed_ticket = sample_ticket(&repo, 11, "Done shell");
    closed_ticket.is_open = false;

    source.seed_ticket(sample_ticket(&repo, 15, "Tickets panel"));
    source.seed_ticket(closed_ticket);
    source.seed_ticket(sample_ticket(&other_repo, 1, "Other repo issue"));

    let open = block_on_ready(source.list_open(&repo))?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].number, 15);

    let found = block_on_ready(source.get(&repo, 15))?;
    assert_eq!(found.as_ref().map(|t| t.number), Some(15));

    // Not found is Ok(None), never Err (PROG-074).
    let missing = block_on_ready(source.get(&repo, 999))?;
    assert_eq!(missing, None);

    block_on_ready(source.claim(&repo, 15))?;
    block_on_ready(source.comment(&repo, 15, "Claimed by agent"))?;
    assert_eq!(source.claimed_tickets(), vec![(repo.clone(), 15)]);
    assert_eq!(
        source.recorded_comments(),
        vec![(repo.clone(), 15, "Claimed by agent".to_string())]
    );

    source.fail_next_call("gh list_open", "auth expired");
    assert_eq!(
        block_on_ready(source.list_open(&repo)),
        Err(CoreError::backend("gh list_open", "auth expired"))
    );
    Ok(())
}

#[test]
fn grouping_classifies_frontier_active_blocked_and_filters_by_repo() -> Result<(), CoreError> {
    let main_repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    let side_repo = RepoSlug::parse("constdecimalserrno/side-project")?;

    let mut t12_active = sample_ticket(&main_repo, 12, "Session state machine");
    t12_active.labels.push(READY_FOR_AGENT_LABEL.into());

    let mut t15_ready = sample_ticket(&main_repo, 15, "Tickets panel");
    t15_ready.labels.push(READY_FOR_AGENT_LABEL.into());

    let t16_unlabeled = sample_ticket(&main_repo, 16, "Keep alive toggle");

    let mut t18_native_blocked = sample_ticket(&main_repo, 18, "MCP server");
    t18_native_blocked.open_blocker_count = 4;

    let mut t19_fallback_blocked = sample_ticket(&main_repo, 19, "Follow-up task");
    t19_fallback_blocked.blocked_by_numbers = vec![15];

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

    // Frontier orders ready-for-agent first, then by (repo, number).
    let frontier_ids: Vec<String> = all_grouped
        .frontier
        .iter()
        .map(|g| format!("{}#{}", g.record.repository.name(), g.record.number))
        .collect();
    assert_eq!(
        frontier_ids,
        vec![
            "code-buddy#15",
            "side-project#3",
            "code-buddy#16",
            "code-buddy#20",
        ]
    );

    let blocked_numbers: Vec<u64> = all_grouped
        .blocked
        .iter()
        .map(|g| g.record.number)
        .collect();
    assert_eq!(blocked_numbers, vec![18, 19]);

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
fn fallback_body_parsers_extract_blockers_and_parent() {
    let body = "Part of #10\nBlocked by: #12, #15 and #17\n\nDetails follow.";
    assert_eq!(extract_fallback_parent(body), Some(10));
    assert_eq!(extract_fallback_blockers(body), vec![12, 15, 17]);

    assert_eq!(extract_fallback_parent("No parent line here"), None);
    assert!(extract_fallback_blockers("No blockers here").is_empty());
}

#[test]
fn config_parser_handles_defaults_tables_multiline_arrays_and_rejects_bad_toml()
-> Result<(), CoreError> {
    let empty = parse_tickets_config("")?;
    assert!(empty.watched_repos.is_empty());
    assert_eq!(empty.default_host, HostId::new(DEFAULT_DISPATCH_HOST));
    assert_eq!(empty.default_agent, DEFAULT_DISPATCH_AGENT);
    assert!(empty.repo_paths.is_empty());

    let toml_text = r#"
# Watched GitHub repositories
[tickets]
watched_repos = [
  "constdecimalserrno/code-buddy",
  "constdecimalserrno/harness",
]

[dispatch]
default_host = "mbp"
default_agent = "claude"

[repos]
"constdecimalserrno/code-buddy" = "/Volumes/Tabletop/Office/code-buddy"
"#;

    let parsed = parse_tickets_config(toml_text)?;
    assert_eq!(
        parsed.watched_repos,
        vec![
            RepoSlug::parse("constdecimalserrno/code-buddy")?,
            RepoSlug::parse("constdecimalserrno/harness")?,
        ]
    );
    assert_eq!(parsed.default_host, HostId::new("mbp"));
    assert_eq!(parsed.default_agent, "claude");
    assert_eq!(
        parsed
            .repo_paths
            .get(&RepoSlug::parse("constdecimalserrno/code-buddy")?)
            .map(String::as_str),
        Some("/Volumes/Tabletop/Office/code-buddy")
    );

    let bad_slug = parse_tickets_config("[tickets]\nwatched_repos = [\"invalid-slug\"]\n");
    assert!(matches!(bad_slug, Err(CoreError::InvalidConfig { .. })));

    let bad_syntax = parse_tickets_config("[tickets\nwatched_repos = []\n");
    assert!(matches!(bad_syntax, Err(CoreError::InvalidConfig { .. })));

    let empty_agent = parse_tickets_config("[dispatch]\ndefault_agent = \"   \"\n");
    assert!(matches!(empty_agent, Err(CoreError::InvalidConfig { .. })));
    Ok(())
}

#[test]
fn github_remote_url_parser_and_watched_repo_merger_deduplicate_cleanly() -> Result<(), CoreError> {
    let expected = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    for url in [
        "https://github.com/constdecimalserrno/code-buddy.git",
        "https://github.com/constdecimalserrno/code-buddy",
        "git@github.com:constdecimalserrno/code-buddy.git",
        "ssh://git@github.com/constdecimalserrno/code-buddy.git",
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
fn worktree_dispatch_planner_builds_paths_branches_and_agent_invocations() -> Result<(), CoreError>
{
    assert_eq!(
        slugify_issue_title("Build: Right-hand GitHub Issues Tickets Panel & 1-click Dispatch!"),
        "build-right-hand-github-issues-tickets-panel-1-c"
    );
    assert_eq!(slugify_issue_title("!!!"), "ticket");

    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    let ticket = sample_ticket(&repo, 15, "Build: Right-hand Tickets Panel");

    let plan = plan_worktree_dispatch(&DispatchRequest {
        ticket: ticket.clone(),
        repo_root: "/Volumes/Tabletop/Office/code-buddy".into(),
        host_id: HostId::new(DEFAULT_DISPATCH_HOST),
        agent_command: DEFAULT_DISPATCH_AGENT.into(),
    })?;

    assert_eq!(
        plan.worktree_parent_dir,
        "/Volumes/Tabletop/Office/code-buddy-wt"
    );
    assert_eq!(
        plan.worktree_path,
        "/Volumes/Tabletop/Office/code-buddy-wt/issue-15"
    );
    assert_eq!(plan.branch_name, "cb/15-build-right-hand-tickets-panel");
    assert_eq!(
        plan.setup_script_relative_path,
        WORKTREE_SETUP_HOOK_RELATIVE_PATH
    );
    assert_eq!(plan.host_id, HostId::new("mini"));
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

    let empty_root = plan_worktree_dispatch(&DispatchRequest {
        ticket,
        repo_root: "   ".into(),
        host_id: HostId::new("mini"),
        agent_command: "agy".into(),
    });
    assert!(matches!(
        empty_root,
        Err(CoreError::InvalidDispatchRequest { .. })
    ));
    Ok(())
}

#[test]
fn controller_links_ticket_session_and_buddy_and_focuses_linked_session() -> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
    assert!(controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini")));
    assert!(!controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini")));

    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    let ticket_rec = sample_ticket(&repo, 15, "Tickets panel");
    controller.sync_tickets(vec![
        ticket_rec.to_domain_ticket(TicketState::Frontier, None),
    ]);

    let s1 = controller.create_session(&HostId::new("mbp"), "shell-1".into(), None)?;
    let s2 = controller.create_session(
        &HostId::new("mini"),
        "#15 Tickets panel".into(),
        Some("/Volumes/Tabletop/Office/code-buddy-wt/issue-15".into()),
    )?;
    controller.focus_session(s1)?;
    assert_eq!(controller.active_session_id(), Some(s1));

    controller.link_session_to_ticket(
        s2,
        ticket_rec.id.clone(),
        Some("#15 Tickets panel".into()),
    )?;
    assert_eq!(
        controller
            .session(s2)
            .and_then(|s| s.linked_ticket_id.as_ref()),
        Some(&ticket_rec.id)
    );
    assert_eq!(
        controller
            .buddy_for_session(s2)
            .and_then(|b| b.note.as_deref()),
        Some("#15 Tickets panel")
    );
    assert_eq!(controller.tickets()[0].linked_session_id, Some(s2));
    assert_eq!(controller.tickets()[0].state, TicketState::Active);

    // Clicking the linked Ticket focuses Session 2 immediately.
    let focused = controller.focus_ticket_session(&ticket_rec.id)?;
    assert_eq!(focused, s2);
    assert_eq!(controller.active_session_id(), Some(s2));

    // Unlinked ticket returns UnknownTicket.
    let unknown_ticket = TicketId::new("constdecimalserrno/code-buddy#999");
    assert_eq!(
        controller.focus_ticket_session(&unknown_ticket),
        Err(CoreError::UnknownTicket(unknown_ticket))
    );
    Ok(())
}
