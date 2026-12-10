use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    BuddyIconId, BuddySpecies, BuddyStateController, CockpitController,
    DEFAULT_SESSION_HISTORY_RELATIVE_PATH, Host, HostId, MAX_SESSION_HISTORY_ENTRIES,
    SESSION_HISTORY_SCHEMA_VERSION, SessionHistory, SessionHistoryEntry, SessionHistoryError,
    SessionTrackerItem, SessionTrackerSection, StandardBuddy, TicketId, UnattachedPaneItem,
    capture_closed_session_history_entry, default_session_history_path, format_relative_closed_age,
    load_session_history, parse_session_history, rank_session_tracker_items,
    save_session_history_atomic, serialize_session_history,
};

/// Monotonic counter isolating per-test temporary directories across parallel test threads.
static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory fixture removed automatically when a session-history test ends.
struct TempDirGuard {
    /// Absolute path of the created temporary fixture directory.
    path: PathBuf,
}

impl TempDirGuard {
    /// Creates a unique temporary directory prefixed with `label` under `std::env::temp_dir()`.
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-session-history-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Returns the path of this temporary fixture directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_entry(
    title: &str,
    host: &str,
    cwd: Option<&str>,
    pane_id: Option<&str>,
    closed_at_ms: u64,
) -> SessionHistoryEntry {
    SessionHistoryEntry {
        session_id: None,
        title: title.into(),
        host_id: HostId::new(host),
        working_directory: cwd.map(ToString::to_string),
        tmux_pane_id: pane_id.map(ToString::to_string),
        buddy_species: Some(BuddySpecies::OwoBot),
        buddy_icon: None,
        linked_ticket_id: None,
        agent_session_id: None,
        closed_at_ms,
    }
}

#[test]
fn default_history_path_sits_next_to_sessions_json() {
    let path = default_session_history_path(Path::new("/home/user"));
    assert_eq!(
        path,
        Path::new("/home/user").join(DEFAULT_SESSION_HISTORY_RELATIVE_PATH)
    );
    assert!(
        path.ends_with("Library/Application Support/owo/mux/session-history.json"),
        "unexpected path: {}",
        path.display()
    );
}

#[test]
fn save_and_load_round_trip_preserves_all_fields_and_sets_0600_mode()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("roundtrip")?;
    let file_path = dir.path().join("nested/session-history.json");

    let mut history = SessionHistory::new();
    history.record(SessionHistoryEntry {
        session_id: Some("s-164".into()),
        title: "Ticket #164 worker".into(),
        host_id: HostId::new("devbox"),
        working_directory: Some("/workspace/owo-mux".into()),
        tmux_pane_id: Some("%7".into()),
        buddy_species: Some(BuddySpecies::Pip),
        buddy_icon: Some(BuddyIconId::OwOStandard(StandardBuddy::Spark)),
        linked_ticket_id: Some(TicketId::new("OwO-Workshop/owo-mux#164")),
        agent_session_id: Some("11111111-2222-4333-8444-555555555555".into()),
        closed_at_ms: 1_700_000_000_000,
    });
    history.record(SessionHistoryEntry {
        session_id: Some("s-42".into()),
        title: "Local shell".into(),
        host_id: HostId::new("local"),
        working_directory: None,
        tmux_pane_id: None,
        buddy_species: Some(BuddySpecies::Pincer),
        buddy_icon: None,
        linked_ticket_id: None,
        agent_session_id: None,
        closed_at_ms: 1_700_000_050_000,
    });

    save_session_history_atomic(&file_path, &history)?;

    #[cfg(unix)]
    {
        let metadata = fs::metadata(&file_path)?;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }

    let loaded = load_session_history(&file_path)?;
    assert_eq!(loaded, Some(history));
    let Some(loaded_history) = loaded else {
        return Err("expected loaded session history".into());
    };
    assert_eq!(loaded_history.entries()[0].title, "Local shell");
    assert_eq!(loaded_history.entries()[1].title, "Ticket #164 worker");
    assert_eq!(
        loaded_history.entries()[1].buddy_icon,
        Some(BuddyIconId::OwOStandard(StandardBuddy::Spark))
    );
    assert_eq!(
        loaded_history.entries()[1].linked_ticket_id,
        Some(TicketId::new("OwO-Workshop/owo-mux#164"))
    );
    assert_eq!(
        loaded_history.entries()[1].agent_session_id.as_deref(),
        Some("11111111-2222-4333-8444-555555555555")
    );
    assert_eq!(loaded_history.entries()[0].agent_session_id, None);

    Ok(())
}

#[test]
fn load_missing_file_returns_ok_none() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("missing")?;
    let missing = dir.path().join("does-not-exist.json");
    let result = load_session_history(&missing)?;
    assert_eq!(result, None);
    Ok(())
}

#[test]
fn parse_rejects_malformed_json_and_unsupported_version() {
    let bad_json = parse_session_history("{not json");
    assert!(matches!(bad_json, Err(SessionHistoryError::Parse(_))));

    let bad_version_payload = format!(
        r#"{{"version":{},"entries":[]}}"#,
        SESSION_HISTORY_SCHEMA_VERSION + 1
    );
    let bad_version = parse_session_history(&bad_version_payload);
    assert_eq!(
        bad_version,
        Err(SessionHistoryError::UnsupportedVersion(
            u64::from(SESSION_HISTORY_SCHEMA_VERSION) + 1
        ))
    );

    let missing_title =
        r#"{"version":1,"entries":[{"host_id":"local","title":"  ","closed_at_ms":100}]}"#;
    assert!(matches!(
        parse_session_history(missing_title),
        Err(SessionHistoryError::Parse(_))
    ));
}

#[test]
fn record_deduplicates_by_host_and_pane_id_or_host_cwd_title_most_recent_first() {
    let mut history = SessionHistory::new();
    history.record(sample_entry(
        "old remote title",
        "devbox",
        Some("/repo/a"),
        Some("%4"),
        1_000,
    ));
    history.record(sample_entry(
        "local work",
        "local",
        Some("/repo/b"),
        None,
        2_000,
    ));
    history.record(sample_entry(
        "renamed remote title",
        "devbox",
        Some("/repo/a-moved"),
        Some("%4"),
        3_000,
    ));
    history.record(sample_entry(
        "local work",
        "local",
        Some("/repo/b"),
        None,
        4_000,
    ));

    assert_eq!(history.len(), 2);
    assert_eq!(history.entries()[0].title, "local work");
    assert_eq!(history.entries()[0].closed_at_ms, 4_000);
    assert_eq!(history.entries()[1].title, "renamed remote title");
    assert_eq!(history.entries()[1].tmux_pane_id.as_deref(), Some("%4"));
    assert_eq!(history.entries()[1].closed_at_ms, 3_000);
}

#[test]
fn history_caps_at_100_entries_keeping_most_recent() -> Result<(), SessionHistoryError> {
    let mut history = SessionHistory::new();
    for idx in 0..(MAX_SESSION_HISTORY_ENTRIES + 25) {
        let ts = (idx as u64 + 1) * 1_000;
        history.record(sample_entry(
            &format!("Session #{idx}"),
            "local",
            Some(&format!("/work/{idx}")),
            None,
            ts,
        ));
    }

    assert_eq!(history.len(), MAX_SESSION_HISTORY_ENTRIES);
    assert_eq!(
        history.entries()[0].title,
        format!("Session #{}", MAX_SESSION_HISTORY_ENTRIES + 24)
    );
    assert_eq!(
        history.entries()[MAX_SESSION_HISTORY_ENTRIES - 1].title,
        "Session #25"
    );

    let serialized = serialize_session_history(&history);
    let reparsed = parse_session_history(&serialized)?;
    assert_eq!(reparsed.len(), MAX_SESSION_HISTORY_ENTRIES);
    assert_eq!(reparsed, history);
    Ok(())
}

#[test]
fn remove_entry_and_clear_update_history_cleanly() {
    let mut history = SessionHistory::new();
    let first = sample_entry("Alpha", "local", Some("/a"), None, 1_000);
    let second = sample_entry("Beta", "devbox", Some("/b"), Some("%2"), 2_000);
    history.record(first.clone());
    history.record(second.clone());

    assert!(history.remove_entry(&first));
    assert!(!history.remove_entry(&first));
    assert_eq!(history.len(), 1);
    assert_eq!(history.entries()[0], second);

    assert!(history.clear());
    assert!(!history.clear());
    assert!(history.is_empty());
}

#[test]
fn capture_closed_session_extracts_title_host_cwd_buddy_ticket_and_pane_id()
-> Result<(), Box<dyn std::error::Error>> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "MacBook Pro"));
    controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    let session_id = controller.create_session(
        &HostId::new("devbox"),
        "Refactor parser".into(),
        Some("/workspace/owo-mux".into()),
    )?;
    controller.link_session_to_ticket(
        session_id,
        TicketId::new("OwO-Workshop/owo-mux#164"),
        None,
    )?;

    let mut buddies = BuddyStateController::new();
    buddies.set_species_override(session_id, BuddySpecies::Hex);

    let Some(captured) =
        capture_closed_session_history_entry(&controller, &buddies, session_id, 9_999_000, |id| {
            (id == session_id).then(|| "%9".to_string())
        })
    else {
        return Err("expected captured session history entry".into());
    };

    assert_eq!(captured.title, "Refactor parser");
    assert_eq!(captured.host_id, HostId::new("devbox"));
    assert_eq!(
        captured.working_directory.as_deref(),
        Some("/workspace/owo-mux")
    );
    assert_eq!(captured.tmux_pane_id.as_deref(), Some("%9"));
    assert_eq!(captured.buddy_species, Some(BuddySpecies::Hex));
    assert_eq!(
        captured.linked_ticket_id,
        Some(TicketId::new("OwO-Workshop/owo-mux#164"))
    );
    assert_eq!(captured.closed_at_ms, 9_999_000);

    let default_session_id = controller.create_session(
        &HostId::new("local"),
        "Default pack session".into(),
        Some("/home/user".into()),
    )?;
    let Some(default_captured) = capture_closed_session_history_entry(
        &controller,
        &buddies,
        default_session_id,
        10_000_000,
        |_| None,
    ) else {
        return Err("expected captured default session entry".into());
    };
    assert_eq!(
        default_captured.buddy_species, None,
        "unoverridden default Pack 1 species must not be persisted so active non-Pack-1 icon packs are preserved"
    );
    assert_eq!(default_captured.buddy_icon, None);
    Ok(())
}

#[test]
fn record_keeps_newer_matching_entry_and_unrecognized_icon_clears_legacy_species()
-> Result<(), SessionHistoryError> {
    let mut history = SessionHistory::new();
    history.record(sample_entry(
        "Newer close",
        "devbox",
        Some("/repo"),
        Some("%4"),
        5_000,
    ));
    history.record(sample_entry(
        "Older stale close",
        "devbox",
        Some("/repo"),
        Some("%4"),
        2_000,
    ));
    assert_eq!(history.len(), 1);
    assert_eq!(history.entries()[0].title, "Newer close");
    assert_eq!(history.entries()[0].closed_at_ms, 5_000);
    assert_eq!(
        history
            .find_by_tmux_pane(&HostId::new("devbox"), "%4")
            .map(|entry| entry.title.as_str()),
        Some("Newer close")
    );

    let future_icon_json = r#"{"version":1,"entries":[{"host_id":"local","title":"Future icon","buddy_icon":"future-pack:alien","buddy_species":"crypto","closed_at_ms":1000}]}"#;
    let parsed = parse_session_history(future_icon_json)?;
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed.entries()[0].buddy_icon, None);
    assert_eq!(parsed.entries()[0].buddy_species, None);
    Ok(())
}

#[test]
fn format_relative_closed_age_handles_boundaries_and_clock_skew() {
    let base = 10_000_000_000u64;
    assert_eq!(format_relative_closed_age(base + 5_000, base), "just now");
    assert_eq!(format_relative_closed_age(base, base), "just now");
    assert_eq!(format_relative_closed_age(base - 59_999, base), "just now");
    assert_eq!(format_relative_closed_age(base - 60_000, base), "1m ago");
    assert_eq!(
        format_relative_closed_age(base - 59 * 60_000, base),
        "59m ago"
    );
    assert_eq!(
        format_relative_closed_age(base - 60 * 60_000, base),
        "1h ago"
    );
    assert_eq!(
        format_relative_closed_age(base - 23 * 3_600_000, base),
        "23h ago"
    );
    assert_eq!(
        format_relative_closed_age(base - 24 * 3_600_000, base),
        "1d ago"
    );
}

#[test]
fn rank_session_tracker_items_orders_unattached_before_history_and_fuzzy_matches_title_host_cwd() {
    let unattached = vec![UnattachedPaneItem {
        host_id: HostId::new("devbox"),
        tmux_pane_id: "%5".into(),
        tmux_window_id: "@2".into(),
        title: "cargo-watch".into(),
        working_directory: Some("/workspace/owo-mux".into()),
        current_command: Some("cargo".into()),
    }];
    let history = vec![
        sample_entry(
            "API migrations",
            "local",
            Some("/home/user/backend-api"),
            None,
            5_000,
        ),
        sample_entry(
            "Duplicate of live pane %5",
            "devbox",
            Some("/workspace/owo-mux"),
            Some("%5"),
            4_500,
        ),
        sample_entry(
            "UI polish",
            "devbox",
            Some("/workspace/Office/blog"),
            Some("%11"),
            4_000,
        ),
    ];

    let empty = rank_session_tracker_items("", &unattached, &history);
    assert_eq!(empty.len(), 3);
    assert_eq!(
        empty[0].item.section(),
        SessionTrackerSection::UnattachedLivePanes
    );
    assert_eq!(
        empty[1].item.section(),
        SessionTrackerSection::PreviousSessions
    );
    assert_eq!(empty[1].item.title(), "API migrations");
    assert_eq!(empty[2].item.title(), "UI polish");

    let by_host_and_cwd = rank_session_tracker_items("devbox blog", &unattached, &history);
    assert_eq!(by_host_and_cwd.len(), 1);
    assert!(matches!(
        &by_host_and_cwd[0].item,
        SessionTrackerItem::PreviousSession(entry) if entry.title == "UI polish"
    ));
    assert!(!by_host_and_cwd[0].subtitle_matched_indices.is_empty());

    let by_title = rank_session_tracker_items("crgw", &unattached, &history);
    assert_eq!(by_title.len(), 1);
    assert!(matches!(
        &by_title[0].item,
        SessionTrackerItem::UnattachedPane(pane) if pane.tmux_pane_id == "%5"
    ));
    assert!(!by_title[0].title_matched_indices.is_empty());
}

#[test]
fn closing_a_webview_session_records_no_history_entry() -> Result<(), Box<dyn std::error::Error>> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let (session_id, _) = controller.open_webview_session(
        &HostId::new("local"),
        owo_mux_core::OwOUiWebViewTarget::new(owo_mux_core::OwOUiSurface::Mux, None)?,
    )?;
    let buddies = BuddyStateController::new();
    assert_eq!(
        capture_closed_session_history_entry(&controller, &buddies, session_id, 1, |_| None),
        None
    );
    Ok(())
}

#[test]
fn session_history_falls_back_to_legacy_owo_mux_and_migrates_with_0700_0600()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDirGuard::new("history-migrate")?;
    let canonical = default_session_history_path(home.path());
    let legacy = home
        .path()
        .join(owo_mux_core::LEGACY_SESSION_HISTORY_RELATIVE_PATH);

    let mut legacy_history = SessionHistory::new();
    legacy_history.record(sample_entry("Legacy Closed", "local", Some("/tmp"), None, 100));
    save_session_history_atomic(&legacy, &legacy_history)?;

    assert_eq!(load_session_history(&canonical)?, Some(legacy_history));

    let mut migrated = SessionHistory::new();
    migrated.record(sample_entry("Canonical Closed", "local", Some("/tmp"), None, 200));
    save_session_history_atomic(&canonical, &migrated)?;

    let owo_dir = home.path().join("Library/Application Support/owo");
    let mux_dir = owo_dir.join("mux");
    assert_eq!(
        fs::symlink_metadata(&owo_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&mux_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&canonical)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(load_session_history(&canonical)?, Some(migrated));
    Ok(())
}

#[test]
fn agent_session_id_is_backward_compatible_captured_on_close_and_searchable()
-> Result<(), Box<dyn std::error::Error>> {
    // 1. Legacy session-history.json without `agent_session_id` parses cleanly with `None`.
    let legacy_json = r#"{"version":1,"entries":[{"title":"Legacy session","host_id":"local","working_directory":"/work/app","tmux_pane_id":null,"buddy_species":"owobot","buddy_icon":null,"linked_ticket_id":null,"closed_at_ms":1700000000000}]}"#;
    let parsed_legacy = parse_session_history(legacy_json)?;
    assert_eq!(parsed_legacy.len(), 1);
    assert_eq!(parsed_legacy.entries()[0].agent_session_id, None);

    // 2. Capture from a live Session copies `agent_session_id` into `SessionHistoryEntry`.
    let local = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    let buddies = BuddyStateController::new();
    let session_id =
        controller.create_session(&local, "Claude Worker".into(), Some("/work/owo-mux".into()))?;
    assert!(controller.set_session_agent_session_id(
        session_id,
        Some("  aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee  ".into()),
    )?);
    assert!(!controller.set_session_agent_session_id(
        session_id,
        Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into()),
    )?);

    let captured =
        capture_closed_session_history_entry(&controller, &buddies, session_id, 1_700_000_123_000, |_| None)
            .ok_or("expected captured history entry")?;
    assert_eq!(
        captured.agent_session_id.as_deref(),
        Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")
    );

    // 3. Round-trip serialize -> parse preserves `agent_session_id`.
    let mut history = SessionHistory::new();
    history.record(captured.clone());
    let serialized = serialize_session_history(&history);
    assert!(serialized.contains("\"agent_session_id\":\"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee\""));
    let reparsed = parse_session_history(&serialized)?;
    assert_eq!(reparsed, history);

    // 4. Session Tracker search indexes `agent_session_id`.
    let ranked = rank_session_tracker_items("8ddd-eeee", &[], reparsed.entries());
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].item.title(), "Claude Worker");
    let no_match = rank_session_tracker_items("9999-zzzz", &[], reparsed.entries());
    assert!(no_match.is_empty());

    Ok(())
}

#[test]
fn capture_closed_session_history_entry_skips_helper_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    let local = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    let buddies = BuddyStateController::new();
    let helper_id = controller.create_session(&local, "OwO Helper".into(), None)?;
    controller.set_session_helper(helper_id, true)?;

    assert_eq!(
        capture_closed_session_history_entry(&controller, &buddies, helper_id, 1_700_000_000_000, |_| None),
        None
    );
    Ok(())
}

#[test]
fn session_history_persists_new_session_command_and_display_session_id()
-> Result<(), Box<dyn std::error::Error>> {
    let mut history = SessionHistory::new();
    assert_eq!(history.new_session_command(), None);
    assert!(history.set_new_session_command(Some("  claude --model sonnet\n\x07 ")));
    assert_eq!(
        history.new_session_command(),
        Some("claude --model sonnet")
    );
    assert!(!history.set_new_session_command(Some("claude --model sonnet")));

    let mut entry = sample_entry("Shell Tab", "local", Some("/tmp"), None, 1_700_000_123_456);
    entry.session_id = Some("s-7".into());
    assert_eq!(entry.display_session_id(), "s-7");
    history.record(entry);

    let serialized = serialize_session_history(&history);
    assert!(serialized.contains("\"new_session_command\":\"claude --model sonnet\""));
    assert!(serialized.contains("\"session_id\":\"s-7\""));
    let reparsed = parse_session_history(&serialized)?;
    assert_eq!(reparsed, history);

    assert!(history.clear());
    assert!(history.is_empty());
    assert_eq!(
        history.new_session_command(),
        Some("claude --model sonnet")
    );
    assert!(history.set_new_session_command(None));
    assert_eq!(history.new_session_command(), None);
    Ok(())
}
