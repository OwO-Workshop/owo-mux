#![cfg(feature = "sim")]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    BuddyIconId, BuddySpecies, BuddyStateController, CockpitRuntime, CoreError, Host, HostId,
    IconPackId, MAX_FOLDER_ID_BYTES, MAX_PERSISTED_FOLDERS, MAX_PERSISTED_SESSIONS,
    MAX_SESSIONS_STATE_BYTES, PersistedSession, PersistedSessionsState, SessionId,
    SessionPersistenceError, SidebarMode, SimSessionBackend, SimTerminalBackend, TerminalSize,
    TicketId, apply_restored_session_metadata, capture_persisted_sessions,
    capture_persisted_sessions_preserving_order, clear_dismissed_remote_pane,
    default_sessions_state_path, is_remote_pane_dismissed, load_sessions_state,
    parse_sessions_state, record_dismissed_remote_pane, resolve_restored_working_directory,
    save_sessions_state_atomic, serialize_sessions_state, should_auto_adopt_discovered_remote_pane,
    take_matching_persisted_remote,
};

/// Monotonic counter isolating per-test temporary directories across parallel test threads.
static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory fixture removed automatically when a persistence test ends.
struct TempDirGuard {
    /// Absolute path of the created temporary fixture directory.
    path: PathBuf,
}

impl TempDirGuard {
    /// Creates a unique temporary directory prefixed with `prefix` under `std::env::temp_dir()`.
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("owo-mux-{prefix}-{}-{seq}", std::process::id()));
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

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

/// Terminal factory constructing an in-memory `SimTerminalBackend` at `size`.
fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

/// Builds a `CockpitRuntime` with local `local` and remote `devbox` Hosts backed by simulated ports.
fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        build_sim_terminal,
    );
    runtime.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    Ok(runtime)
}

#[test]
fn default_sessions_state_path_uses_application_support_directory() {
    let path = default_sessions_state_path(Path::new("/home/user"));
    assert_eq!(
        path,
        PathBuf::from("/home/user/Library/Application Support/owo/mux/sessions.json")
    );
}

#[test]
fn serialize_and_parse_sessions_state_round_trips_all_fields_in_order()
-> Result<(), SessionPersistenceError> {
    let state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: HostId::new("local"),
                title: "API \"Gateway\"\nProd".into(),
                user_named: false,
                working_directory: Some("/home/user/api".into()),
                linked_ticket_id: Some(TicketId::new("owner/repo#31")),
                buddy_species: Some(BuddySpecies::Wisp),
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: Some("Shipping v2".into()),
                active: false,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            PersistedSession {
                host_id: HostId::new("devbox"),
                title: "Remote Fuzzer".into(),
                user_named: false,
                working_directory: Some("/workspace/owo-mux".into()),
                linked_ticket_id: None,
                buddy_species: Some(BuddySpecies::Clack),
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%3".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Condensed,
        dismissed_remote_panes: BTreeMap::from([(
            HostId::new("mini"),
            BTreeSet::from(["%12".to_string(), "%9".to_string()]),
        )]),
    };

    let json = serialize_sessions_state(&state);
    let parsed = parse_sessions_state(&json)?;
    assert_eq!(parsed, state);
    Ok(())
}

#[test]
fn save_and_load_sessions_state_atomic_writes_cleanly_and_recovers_from_missing_or_corrupt_files()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDirGuard::new("sessions-atomic")?;
    let nested_path = temp.path().join("nested").join("sessions.json");

    assert_eq!(load_sessions_state(&nested_path)?, None);

    let first_state = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: HostId::new("local"),
            title: "First".into(),
            user_named: false,
            working_directory: Some("/home/user".into()),
            linked_ticket_id: None,
            buddy_species: Some(BuddySpecies::Pincer),
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: Some("hello".into()),
            active: true,
            tmux_pane_id: None,
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };
    save_sessions_state_atomic(&nested_path, &first_state)?;
    assert_eq!(load_sessions_state(&nested_path)?, Some(first_state));

    let second_state = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: HostId::new("local"),
            title: "Second".into(),
            user_named: false,
            working_directory: None,
            linked_ticket_id: Some(TicketId::new("owner/repo#42")),
            buddy_species: Some(BuddySpecies::Spark),
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: true,
            tmux_pane_id: None,
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Condensed,
        dismissed_remote_panes: BTreeMap::from([(
            HostId::new("mini"),
            BTreeSet::from(["%12".to_string(), "%9".to_string()]),
        )]),
    };
    save_sessions_state_atomic(&nested_path, &second_state)?;
    assert_eq!(load_sessions_state(&nested_path)?, Some(second_state));

    let entries: Vec<String> = fs::read_dir(temp.path().join("nested"))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["sessions.json".to_string()]);

    fs::write(&nested_path, "{ not valid json")?;
    assert!(matches!(
        load_sessions_state(&nested_path),
        Err(SessionPersistenceError::Parse(_))
    ));

    fs::write(&nested_path, r#"{"version":99,"sessions":[]}"#)?;
    assert_eq!(
        load_sessions_state(&nested_path),
        Err(SessionPersistenceError::UnsupportedVersion(99))
    );

    fs::write(&nested_path, r#"{"version":1,"sessions":"oops"}"#)?;
    assert!(matches!(
        load_sessions_state(&nested_path),
        Err(SessionPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn parse_sessions_state_enforces_single_active_marker_and_tolerates_unknown_species()
-> Result<(), SessionPersistenceError> {
    let raw = r#"{
        "version": 1,
        "sessions": [
            {"host_id": "local", "title": "One", "active": true, "buddy_species": "future_pet"},
            {"host_id": "local", "title": "Two", "active": true, "buddy_species": "hex"}
        ]
    }"#;
    let parsed = parse_sessions_state(raw)?;
    assert_eq!(parsed.sessions.len(), 2);
    assert!(parsed.sessions[0].active);
    assert_eq!(parsed.sessions[0].buddy_species, None);
    assert!(!parsed.sessions[1].active);
    assert_eq!(parsed.sessions[1].buddy_species, Some(BuddySpecies::Hex));
    Ok(())
}

#[test]
fn resolve_restored_working_directory_falls_back_to_home_when_directory_missing() {
    let existing =
        |path: &Path| path == Path::new("/home/user") || path == Path::new("/home/user/app");

    assert_eq!(
        resolve_restored_working_directory(Some("/home/user/app/"), Some("/home/user"), existing),
        Some("/home/user/app".into())
    );
    assert_eq!(
        resolve_restored_working_directory(Some("~/app"), Some("/home/user"), existing),
        Some("/home/user/app".into())
    );
    assert_eq!(
        resolve_restored_working_directory(
            Some("/home/user/deleted-worktree"),
            Some("/home/user"),
            existing
        ),
        Some("/home/user".into())
    );
    assert_eq!(
        resolve_restored_working_directory(
            Some("/home/user/deleted-worktree"),
            Some("/home/missing-home"),
            existing
        ),
        None
    );
    assert_eq!(
        resolve_restored_working_directory(None, Some("/home/user"), existing),
        None
    );
}

#[test]
fn capture_and_remote_reassociation_preserves_order_buddies_tickets_and_unadopted_remotes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();

    let s1 = runtime.spawn_local_session("Backend".into(), Some("/home/user/backend".into()))?;
    let s2 = runtime.spawn_local_session("Frontend".into(), Some("/home/user/frontend".into()))?;
    let s3 = runtime.adopt_session(
        &HostId::new("devbox"),
        "Remote Live".into(),
        Some("/workspace/owo-mux".into()),
    )?;
    runtime.focus_session(s2)?;
    runtime.link_session_to_ticket(s1, TicketId::new("owner/repo#31"), Some("#31 Fix".into()))?;
    buddies.set_species_override(s2, BuddySpecies::Wisp);
    buddies.set_note(s2, Some("Custom Note".into()))?;

    let mut pending_remote = vec![
        PersistedSession {
            host_id: HostId::new("devbox"),
            title: "Offline Pane".into(),
            user_named: false,
            working_directory: Some("/workspace/blog".into()),
            linked_ticket_id: Some(TicketId::new("owner/repo#99")),
            buddy_species: Some(BuddySpecies::Pip),
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: Some("Pending".into()),
            active: true,
            tmux_pane_id: Some("%7".into()),
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        },
        PersistedSession {
            host_id: HostId::new("devbox"),
            title: "Stale Duplicate".into(),
            user_named: false,
            working_directory: None,
            linked_ticket_id: None,
            buddy_species: None,
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: false,
            tmux_pane_id: Some("%3".into()),
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        },
    ];

    let captured = capture_persisted_sessions(
        runtime.controller(),
        &buddies,
        &pending_remote,
        |session_id: SessionId| {
            if session_id == s3 {
                Some("%3".into())
            } else {
                None
            }
        },
    );

    assert_eq!(captured.sessions.len(), 4);
    assert_eq!(captured.sessions[0].title, "Backend");
    assert_eq!(captured.sessions[0].buddy_species, None);
    assert_eq!(captured.sessions[0].buddy_icon, None);
    assert_eq!(
        captured.sessions[0].linked_ticket_id,
        Some(TicketId::new("owner/repo#31"))
    );
    assert_eq!(captured.sessions[0].buddy_note.as_deref(), Some("#31 Fix"));
    assert!(!captured.sessions[0].active);

    assert_eq!(captured.sessions[1].title, "Frontend");
    assert_eq!(captured.sessions[1].buddy_species, Some(BuddySpecies::Wisp));
    assert_eq!(
        captured.sessions[1].buddy_note.as_deref(),
        Some("Custom Note")
    );
    assert!(captured.sessions[1].active);

    assert_eq!(captured.sessions[2].title, "Remote Live");
    assert_eq!(captured.sessions[2].buddy_species, None);
    assert_eq!(captured.sessions[2].buddy_icon, None);
    assert_eq!(captured.sessions[2].tmux_pane_id.as_deref(), Some("%3"));
    assert!(!captured.sessions[2].active);

    assert_eq!(captured.sessions[3].title, "Offline Pane");
    assert_eq!(captured.sessions[3].tmux_pane_id.as_deref(), Some("%7"));
    assert!(!captured.sessions[3].active);

    let matched = take_matching_persisted_remote(&mut pending_remote, &HostId::new("devbox"), "%7");
    let Some(restored_meta) = matched else {
        return Err("expected matching persisted remote pane %7".into());
    };
    assert_eq!(restored_meta.title, "Offline Pane");

    let adopted_id = runtime.adopt_session(
        &HostId::new("devbox"),
        restored_meta.title.clone(),
        restored_meta.working_directory.clone(),
    )?;
    apply_restored_session_metadata(&mut runtime, &mut buddies, adopted_id, &restored_meta)?;

    let Some(adopted_session) = runtime.controller().session(adopted_id) else {
        return Err("adopted session missing from controller".into());
    };
    assert_eq!(adopted_session.title, "Offline Pane");
    assert_eq!(
        adopted_session.linked_ticket_id,
        Some(TicketId::new("owner/repo#99"))
    );
    assert_eq!(
        buddies.species_override(adopted_id),
        Some(BuddySpecies::Pip)
    );
    assert_eq!(
        runtime
            .controller()
            .buddy_for_session(adopted_id)
            .and_then(|b| b.note.as_deref()),
        Some("Pending")
    );

    assert_eq!(
        take_matching_persisted_remote(&mut pending_remote, &HostId::new("devbox"), "%7"),
        None
    );
    Ok(())
}

#[test]
fn apply_restored_session_metadata_restores_standalone_note_recovers_oversized_note_and_rejects_unknown_session()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();

    let s1 = runtime.spawn_local_session("Local".into(), None)?;
    let standalone = PersistedSession {
        host_id: HostId::new("local"),
        title: "Local".into(),
        user_named: false,
        working_directory: None,
        linked_ticket_id: None,
        buddy_species: Some(BuddySpecies::Spark),
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: Some("Standalone note".into()),
        active: true,
        tmux_pane_id: None,
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };
    apply_restored_session_metadata(&mut runtime, &mut buddies, s1, &standalone)?;
    assert_eq!(buddies.species_override(s1), Some(BuddySpecies::Spark));
    assert_eq!(buddies.note_override(s1), Some("Standalone note"));

    let s2 = runtime.spawn_local_session("Oversized".into(), None)?;
    let oversized_note = "x".repeat(64);
    let hand_edited = PersistedSession {
        host_id: HostId::new("local"),
        title: "Oversized".into(),
        user_named: false,
        working_directory: None,
        linked_ticket_id: None,
        buddy_species: Some(BuddySpecies::Hex),
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: Some(oversized_note),
        active: false,
        tmux_pane_id: None,
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };
    apply_restored_session_metadata(&mut runtime, &mut buddies, s2, &hand_edited)?;
    assert_eq!(buddies.species_override(s2), Some(BuddySpecies::Hex));
    assert_eq!(buddies.note_override(s2), None);

    let missing_id = SessionId::new(999);
    assert_eq!(
        apply_restored_session_metadata(&mut runtime, &mut buddies, missing_id, &standalone),
        Err(CoreError::UnknownSession(missing_id))
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn save_sessions_state_atomic_sets_owner_only_permissions_and_cleans_up_temp_on_rename_failure()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDirGuard::new("sessions-perms")?;
    let target = temp.path().join("sessions.json");
    save_sessions_state_atomic(&target, &PersistedSessionsState::default())?;
    let mode = fs::metadata(&target)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let dir_target = temp.path().join("existing-dir");
    fs::create_dir_all(&dir_target)?;
    let err = save_sessions_state_atomic(&dir_target, &PersistedSessionsState::default());
    assert!(matches!(err, Err(SessionPersistenceError::Io { .. })));

    let leftover_temps: Vec<String> = fs::read_dir(temp.path())?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp."))
        .collect();
    assert!(leftover_temps.is_empty());
    Ok(())
}

#[test]
fn sidebar_mode_wire_format_visibility_and_toggle_condensed_transitions() {
    assert_eq!(SidebarMode::default(), SidebarMode::Expanded);
    assert_eq!(
        PersistedSessionsState::default().sidebar_mode,
        SidebarMode::Expanded
    );

    assert_eq!(SidebarMode::Expanded.as_str(), "expanded");
    assert_eq!(SidebarMode::Condensed.as_str(), "condensed");

    assert_eq!(
        SidebarMode::from_wire_str("expanded"),
        Some(SidebarMode::Expanded)
    );
    assert_eq!(
        SidebarMode::from_wire_str("  condensed \n"),
        Some(SidebarMode::Condensed)
    );
    assert_eq!(
        SidebarMode::from_wire_str("\thidden "),
        Some(SidebarMode::Condensed)
    );
    assert_eq!(
        SidebarMode::from_wire_str("HIDDEN"),
        Some(SidebarMode::Condensed)
    );
    assert_eq!(SidebarMode::from_wire_str("unknown"), None);
    assert_eq!(SidebarMode::from_wire_str(""), None);

    assert_eq!(
        SidebarMode::Expanded.toggle_condensed(),
        SidebarMode::Condensed
    );
    assert_eq!(
        SidebarMode::Condensed.toggle_condensed(),
        SidebarMode::Expanded
    );
}

#[test]
fn parse_and_serialize_sessions_state_handles_sidebar_mode_compat_and_validation()
-> Result<(), SessionPersistenceError> {
    for mode in [SidebarMode::Expanded, SidebarMode::Condensed] {
        let state = PersistedSessionsState::default().with_sidebar_mode(mode);
        let encoded = serialize_sessions_state(&state);
        assert!(
            encoded.contains(&format!("\"sidebar_mode\":\"{}\"", mode.as_str())),
            "expected encoded json to contain sidebar_mode {}, got {encoded}",
            mode.as_str()
        );
        let decoded = parse_sessions_state(&encoded)?;
        assert_eq!(decoded.sidebar_mode, mode);
    }

    let missing_mode = parse_sessions_state(r#"{"version":1,"sessions":[]}"#)?;
    assert_eq!(missing_mode.sidebar_mode, SidebarMode::Expanded);

    let null_mode = parse_sessions_state(r#"{"version":1,"sessions":[],"sidebar_mode":null}"#)?;
    assert_eq!(null_mode.sidebar_mode, SidebarMode::Expanded);

    let trimmed_mode =
        parse_sessions_state(r#"{"version":1,"sessions":[],"sidebar_mode":"  condensed  "}"#)?;
    assert_eq!(trimmed_mode.sidebar_mode, SidebarMode::Condensed);

    let legacy_hidden_mode =
        parse_sessions_state(r#"{"version":1,"sessions":[],"sidebar_mode":"\thidden "}"#)?;
    assert_eq!(legacy_hidden_mode.sidebar_mode, SidebarMode::Condensed);
    assert_eq!(
        SidebarMode::from_wire_str("hidden"),
        Some(SidebarMode::Condensed)
    );

    let unknown_future_mode =
        parse_sessions_state(r#"{"version":1,"sessions":[],"sidebar_mode":"floating"}"#)?;
    assert_eq!(unknown_future_mode.sidebar_mode, SidebarMode::Expanded);

    for invalid_json in [
        r#"{"version":1,"sessions":[],"sidebar_mode":123}"#,
        r#"{"version":1,"sessions":[],"sidebar_mode":true}"#,
        r#"{"version":1,"sessions":[],"sidebar_mode":[]}"#,
        r#"{"version":1,"sessions":[],"sidebar_mode":{}}"#,
    ] {
        assert_eq!(
            parse_sessions_state(invalid_json),
            Err(SessionPersistenceError::Parse(
                "sidebar_mode must be a string or null".into()
            ))
        );
    }

    Ok(())
}

#[test]
fn capture_and_restore_never_auto_pins_default_owo_standard_sessions_on_relaunch_or_reorder()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();
    assert_eq!(buddies.active_pack(), IconPackId::OwOStandard);

    let s1 = runtime.spawn_local_session("First".into(), None)?;
    let _s2 = runtime.spawn_local_session("Second".into(), None)?;
    let s3 = runtime.spawn_local_session("Explicitly Pinned".into(), None)?;
    buddies.set_species_override(s3, BuddySpecies::Pincer);

    runtime.close_session(s1)?;
    buddies.prune_closed_sessions(runtime.controller().sessions());

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    assert_eq!(captured.sessions.len(), 2);
    assert_eq!(captured.sessions[0].title, "Second");
    assert_eq!(captured.sessions[0].buddy_species, None);
    assert_eq!(captured.sessions[0].buddy_icon, None);
    assert_eq!(captured.sessions[1].title, "Explicitly Pinned");
    assert_eq!(
        captured.sessions[1].buddy_species,
        Some(BuddySpecies::Pincer)
    );
    assert_eq!(
        captured.sessions[1].buddy_icon,
        Some(BuddyIconId::OwOStandard(BuddySpecies::Pincer))
    );

    let encoded = serialize_sessions_state(&captured);
    let decoded = parse_sessions_state(&encoded)?;

    let mut restored_runtime = build_sim_runtime()?;
    let mut restored_buddies = BuddyStateController::new();
    let r1 = restored_runtime.spawn_local_session("Second".into(), None)?;
    let r2 = restored_runtime.spawn_local_session("Explicitly Pinned".into(), None)?;
    apply_restored_session_metadata(
        &mut restored_runtime,
        &mut restored_buddies,
        r1,
        &decoded.sessions[0],
    )?;
    apply_restored_session_metadata(
        &mut restored_runtime,
        &mut restored_buddies,
        r2,
        &decoded.sessions[1],
    )?;

    assert!(!restored_buddies.has_sprite_override(r1));
    assert_eq!(
        restored_buddies.icon_override(r2),
        Some(BuddyIconId::OwOStandard(BuddySpecies::Pincer))
    );

    restored_buddies.set_active_pack(IconPackId::Agent);
    let projected = restored_buddies.project_buddies(restored_runtime.controller(), 0);
    assert_eq!(
        projected[0].icon,
        BuddyIconId::Agent(owo_mux_core::DetectedAgentKind::Shell)
    );
    assert_eq!(
        projected[1].icon,
        BuddyIconId::OwOStandard(BuddySpecies::Pincer)
    );
    Ok(())
}

#[test]
fn persisted_adoption_order_and_partial_startup_capture_preserve_interleaved_custom_order()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::HashMap;

    use owo_mux_core::{
        capture_persisted_sessions_preserving_order, persisted_adoption_target_index,
    };

    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let local = HostId::new("local");
    let devbox_id = HostId::new("devbox");

    let pending_mini_top = PersistedSession {
        host_id: devbox_id.clone(),
        title: "DevBox Top".into(),
        user_named: false,
        working_directory: Some("/workspace".into()),
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: true,
        tmux_pane_id: Some("%5".into()),
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };
    let pending_mini_mid = PersistedSession {
        host_id: devbox_id.clone(),
        title: "DevBox Mid".into(),
        user_named: false,
        working_directory: None,
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: false,
        tmux_pane_id: Some("%2".into()),
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };

    let local_slot1 = runtime.adopt_session(&local, "Local Slot 1".into(), None)?;
    let local_slot3 = runtime.adopt_session(&local, "Local Slot 3".into(), None)?;
    let mut live_saved_slots = HashMap::from([(local_slot1, 1usize), (local_slot3, 3usize)]);

    let partial_snapshot = capture_persisted_sessions_preserving_order(
        runtime.controller(),
        &buddies,
        &[
            (0usize, pending_mini_top.clone()),
            (2usize, pending_mini_mid.clone()),
        ],
        &live_saved_slots,
        |id| {
            if id == local_slot1 {
                Some("%1".into())
            } else if id == local_slot3 {
                Some("%0".into())
            } else {
                None
            }
        },
    );
    let partial_titles: Vec<&str> = partial_snapshot
        .sessions
        .iter()
        .map(|entry| entry.title.as_str())
        .collect();
    assert_eq!(
        partial_titles,
        vec!["DevBox Top", "Local Slot 1", "DevBox Mid", "Local Slot 3"]
    );
    let active_flags: Vec<bool> = partial_snapshot
        .sessions
        .iter()
        .map(|entry| entry.active)
        .collect();
    assert_eq!(active_flags, vec![false, true, false, false]);

    let devbox_slot0 = runtime.adopt_session(&devbox_id, "DevBox Top".into(), None)?;
    let target0 = persisted_adoption_target_index(
        runtime.controller().sessions(),
        devbox_slot0,
        0,
        &live_saved_slots,
    );
    assert_eq!(target0, Some(0));
    if let Some(target_idx) = target0 {
        runtime.reorder_session(devbox_slot0, target_idx)?;
    }
    live_saved_slots.insert(devbox_slot0, 0);

    let devbox_slot2 = runtime.adopt_session(&devbox_id, "DevBox Mid".into(), None)?;
    let target2 = persisted_adoption_target_index(
        runtime.controller().sessions(),
        devbox_slot2,
        2,
        &live_saved_slots,
    );
    assert_eq!(target2, Some(2));
    if let Some(target_idx) = target2 {
        runtime.reorder_session(devbox_slot2, target_idx)?;
    }
    live_saved_slots.insert(devbox_slot2, 2);

    let unsaved_new = runtime.adopt_session(&devbox_id, "Brand New".into(), None)?;

    let live_ids: Vec<_> = runtime
        .controller()
        .sessions()
        .iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(
        live_ids,
        vec![
            devbox_slot0,
            local_slot1,
            devbox_slot2,
            local_slot3,
            unsaved_new
        ]
    );

    let late_saved = runtime.adopt_session(&devbox_id, "Late Saved Slot 4".into(), None)?;
    let target4 = persisted_adoption_target_index(
        runtime.controller().sessions(),
        late_saved,
        4,
        &live_saved_slots,
    );
    assert_eq!(target4, Some(4));
    if let Some(target_idx) = target4 {
        runtime.reorder_session(late_saved, target_idx)?;
    }
    live_saved_slots.insert(late_saved, 4);
    assert_eq!(
        runtime
            .controller()
            .sessions()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![
            devbox_slot0,
            local_slot1,
            devbox_slot2,
            local_slot3,
            late_saved,
            unsaved_new,
        ]
    );

    runtime.reorder_session(local_slot3, 0)?;
    let manual_snapshot = capture_persisted_sessions_preserving_order(
        runtime.controller(),
        &buddies,
        &[(
            0usize,
            PersistedSession {
                host_id: devbox_id,
                title: "Offline Pending".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: Some("%99".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        )],
        &HashMap::new(),
        |_| None,
    );
    assert_eq!(manual_snapshot.sessions[0].title, "Local Slot 3");
    assert_eq!(
        manual_snapshot
            .sessions
            .last()
            .map(|entry| entry.title.as_str()),
        Some("Offline Pending")
    );
    Ok(())
}

#[test]
fn dismissed_remote_panes_parse_compat_validation_and_mutation_helpers()
-> Result<(), SessionPersistenceError> {
    let legacy_without_field = parse_sessions_state(r#"{"version":1,"sessions":[]}"#)?;
    assert!(legacy_without_field.dismissed_remote_panes.is_empty());

    let explicit_null =
        parse_sessions_state(r#"{"version":1,"sessions":[],"dismissed_remote_panes":null}"#)?;
    assert!(explicit_null.dismissed_remote_panes.is_empty());

    let parsed = parse_sessions_state(
        r#"{"version":1,"sessions":[],"dismissed_remote_panes":{" mini ":[" %1 ","%2","%1","  "],"empty":[]}}"#,
    )?;
    assert_eq!(parsed.dismissed_remote_panes.len(), 1);
    assert_eq!(
        parsed.dismissed_remote_panes.get(&HostId::new("mini")),
        Some(&BTreeSet::from(["%1".to_string(), "%2".to_string()]))
    );

    let encoded = serialize_sessions_state(&parsed);
    assert!(encoded.contains("\"dismissed_remote_panes\""));
    assert_eq!(parse_sessions_state(&encoded)?, parsed);

    let empty_encoded = serialize_sessions_state(&PersistedSessionsState::default());
    assert!(!empty_encoded.contains("\"dismissed_remote_panes\""));

    assert_eq!(
        parse_sessions_state(r#"{"version":1,"sessions":[],"dismissed_remote_panes":[]}"#),
        Err(SessionPersistenceError::Parse(
            "dismissed_remote_panes must be an object or null".into()
        ))
    );
    assert_eq!(
        parse_sessions_state(
            r#"{"version":1,"sessions":[],"dismissed_remote_panes":{"  ":["%1"]}}"#
        ),
        Err(SessionPersistenceError::Parse(
            "dismissed_remote_panes host key cannot be empty".into()
        ))
    );
    assert_eq!(
        parse_sessions_state(
            r#"{"version":1,"sessions":[],"dismissed_remote_panes":{"mini":"%1"}}"#
        ),
        Err(SessionPersistenceError::Parse(
            "dismissed_remote_panes[mini] must be an array of strings".into()
        ))
    );
    assert_eq!(
        parse_sessions_state(
            r#"{"version":1,"sessions":[],"dismissed_remote_panes":{"mini":[42]}}"#
        ),
        Err(SessionPersistenceError::Parse(
            "dismissed_remote_panes[mini][0] must be a string".into()
        ))
    );

    let mini = HostId::new("mini");
    let mut dismissed = BTreeMap::new();
    assert!(!record_dismissed_remote_pane(
        &mut dismissed,
        mini.clone(),
        "   "
    ));
    assert!(record_dismissed_remote_pane(
        &mut dismissed,
        mini.clone(),
        " %3 "
    ));
    assert!(!record_dismissed_remote_pane(
        &mut dismissed,
        mini.clone(),
        "%3"
    ));
    assert!(is_remote_pane_dismissed(&dismissed, &mini, "%3"));
    assert!(!is_remote_pane_dismissed(&dismissed, &mini, "%4"));
    assert!(!clear_dismissed_remote_pane(&mut dismissed, &mini, "%4"));
    assert!(clear_dismissed_remote_pane(&mut dismissed, &mini, " %3 "));
    assert!(!is_remote_pane_dismissed(&dismissed, &mini, "%3"));
    assert!(dismissed.is_empty());

    let chained =
        PersistedSessionsState::default().with_dismissed_remote_panes(BTreeMap::from([(
            mini.clone(),
            BTreeSet::from(["%8".to_string()]),
        )]));
    assert!(is_remote_pane_dismissed(
        &chained.dismissed_remote_panes,
        &mini,
        "%8"
    ));
    Ok(())
}

#[test]
fn should_auto_adopt_discovered_remote_pane_enforces_saved_roster_and_dismissed_rules() {
    let mini = HostId::new("mini");
    let other = HostId::new("studio");
    let empty_roster = HashSet::new();
    let empty_dismissed = BTreeMap::new();

    assert!(should_auto_adopt_discovered_remote_pane(
        &mini,
        "%1",
        false,
        &empty_roster,
        &empty_dismissed
    ));

    let saved_roster = HashSet::from([mini.clone()]);
    assert!(should_auto_adopt_discovered_remote_pane(
        &mini,
        "%1",
        true,
        &saved_roster,
        &empty_dismissed
    ));
    assert!(!should_auto_adopt_discovered_remote_pane(
        &mini,
        "%2",
        false,
        &saved_roster,
        &empty_dismissed
    ));
    assert!(should_auto_adopt_discovered_remote_pane(
        &other,
        "%9",
        false,
        &saved_roster,
        &empty_dismissed
    ));

    let mut dismissed = BTreeMap::new();
    record_dismissed_remote_pane(&mut dismissed, mini.clone(), "%5");
    assert!(!should_auto_adopt_discovered_remote_pane(
        &mini,
        "%5",
        false,
        &empty_roster,
        &dismissed
    ));
    assert!(should_auto_adopt_discovered_remote_pane(
        &mini,
        "%6",
        false,
        &empty_roster,
        &dismissed
    ));
    assert!(!should_auto_adopt_discovered_remote_pane(
        &mini,
        "%6",
        false,
        &saved_roster,
        &dismissed
    ));
    assert!(should_auto_adopt_discovered_remote_pane(
        &mini,
        "%5",
        true,
        &saved_roster,
        &dismissed
    ));
}

#[test]
fn sessions_state_persists_folders_backward_compatibly_and_normalizes_dangling_folder_ids()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy_json = r#"{"version":1,"sidebar_mode":"expanded","sessions":[{"host_id":"local","title":"shell","working_directory":null,"linked_ticket_id":null,"buddy_species":null,"buddy_icon":null,"buddy_note":null,"active":true,"tmux_pane_id":null}]}"#;
    let legacy = parse_sessions_state(legacy_json)?;
    assert!(legacy.folders.is_empty());
    assert_eq!(legacy.sessions.len(), 1);
    assert_eq!(legacy.sessions[0].folder_id, None);

    let dangling_json = r#"{"version":1,"folders":[{"id":"folder-1","name":"Backend","collapsed":true},{"id":"folder-1","name":"Duplicate","collapsed":false}],"sessions":[{"host_id":"local","title":"api","active":true,"folder_id":"folder-1"},{"host_id":"devbox","title":"worker","active":false,"tmux_pane_id":"%7","folder_id":"folder-missing"}]}"#;
    let parsed = parse_sessions_state(dangling_json)?;
    assert_eq!(parsed.folders.len(), 1);
    assert_eq!(parsed.folders[0].id, "folder-1");
    assert_eq!(parsed.folders[0].name, "Backend");
    assert!(parsed.folders[0].collapsed);
    assert_eq!(parsed.sessions[0].folder_id.as_deref(), Some("folder-1"));
    assert_eq!(parsed.sessions[1].folder_id, None);

    let encoded = serialize_sessions_state(&parsed);
    assert!(encoded.contains("\"folders\""));
    assert_eq!(parse_sessions_state(&encoded)?, parsed);

    let empty_encoded = serialize_sessions_state(&PersistedSessionsState::default());
    assert!(!empty_encoded.contains("\"folders\""));

    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let local_id = HostId::new("local");
    let devbox_id = HostId::new("devbox");
    let s1 = runtime.spawn_local_session("api".into(), None)?;
    let folder = runtime.create_folder("Agents")?;
    runtime.set_session_folder(s1, Some(&folder.id))?;
    runtime.set_folder_collapsed(&folder.id, true)?;

    let pending_remote = vec![PersistedSession {
        host_id: devbox_id.clone(),
        title: "remote-worker".into(),
        user_named: false,
        working_directory: Some("/srv/app".into()),
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: false,
        tmux_pane_id: Some("%11".into()),
        folder_id: Some(folder.id.clone()),
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    }];

    let captured =
        capture_persisted_sessions(runtime.controller(), &buddies, &pending_remote, |_| None);
    assert_eq!(captured.folders.len(), 1);
    assert_eq!(captured.folders[0].id, folder.id);
    assert!(captured.folders[0].collapsed);
    assert_eq!(captured.sessions.len(), 2);
    assert_eq!(
        captured.sessions[0].folder_id.as_deref(),
        Some(folder.id.as_str())
    );
    assert_eq!(
        captured.sessions[1].folder_id.as_deref(),
        Some(folder.id.as_str())
    );

    let mut restored_runtime = build_sim_runtime()?;
    let mut restored_buddies = BuddyStateController::new();
    restored_runtime.restore_folders(captured.folders.clone());
    let adopted_remote =
        restored_runtime.adopt_session(&devbox_id, "remote-worker".into(), None)?;
    apply_restored_session_metadata(
        &mut restored_runtime,
        &mut restored_buddies,
        adopted_remote,
        &captured.sessions[1],
    )?;
    assert_eq!(
        restored_runtime
            .controller()
            .session(adopted_remote)
            .and_then(|s| s.folder_id.as_deref()),
        Some(folder.id.as_str())
    );
    assert_eq!(restored_runtime.controller().sessions().len(), 1);
    let _ = local_id;
    Ok(())
}

#[test]
fn reordered_folders_round_trip_through_sessions_json_and_remote_adoption()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let devbox_id = HostId::new("devbox");
    let s_local = runtime.spawn_local_session("local-api".into(), None)?;

    let f_alpha = runtime.create_folder("Alpha")?;
    let f_beta = runtime.create_folder("Beta")?;
    let f_gamma = runtime.create_folder("Gamma")?;
    runtime.set_folder_collapsed(&f_beta.id, true)?;
    runtime.set_session_folder(s_local, Some(&f_alpha.id))?;

    assert!(runtime.reorder_folder(&f_gamma.id, 0)?);
    assert!(runtime.reorder_folder(&f_alpha.id, 2)?);

    let pending_remote = vec![(
        1usize,
        PersistedSession {
            host_id: devbox_id.clone(),
            title: "remote-worker".into(),
            user_named: false,
            working_directory: Some("/srv/app".into()),
            linked_ticket_id: None,
            buddy_species: None,
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: false,
            tmux_pane_id: Some("%21".into()),
            folder_id: Some(f_gamma.id.clone()),
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        },
    )];
    let live_saved_slots = HashMap::from([(s_local, 0usize)]);

    let captured = capture_persisted_sessions_preserving_order(
        runtime.controller(),
        &buddies,
        &pending_remote,
        &live_saved_slots,
        |_| None,
    );
    let serialized = serialize_sessions_state(&captured);
    let reparsed = parse_sessions_state(&serialized)?;
    assert_eq!(
        reparsed
            .folders
            .iter()
            .map(|folder| (folder.id.as_str(), folder.name.as_str(), folder.collapsed))
            .collect::<Vec<_>>(),
        vec![
            (f_gamma.id.as_str(), "Gamma", false),
            (f_beta.id.as_str(), "Beta", true),
            (f_alpha.id.as_str(), "Alpha", false),
        ]
    );

    let mut restored_runtime = build_sim_runtime()?;
    let mut restored_buddies = BuddyStateController::new();
    restored_runtime.restore_folders(reparsed.folders.clone());
    let adopted_remote =
        restored_runtime.adopt_session(&devbox_id, "remote-worker".into(), None)?;
    apply_restored_session_metadata(
        &mut restored_runtime,
        &mut restored_buddies,
        adopted_remote,
        &reparsed.sessions[1],
    )?;

    assert_eq!(
        restored_runtime
            .controller()
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f_gamma.id.as_str(), f_beta.id.as_str(), f_alpha.id.as_str()]
    );
    assert_eq!(
        restored_runtime
            .controller()
            .session(adopted_remote)
            .and_then(|session| session.folder_id.as_deref()),
        Some(f_gamma.id.as_str())
    );
    Ok(())
}

#[test]
fn persisted_session_custom_buddy_id_round_trips_and_defaults_none_for_legacy_json()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy_json = r#"{
      "version": 1,
      "sessions": [
        {"host_id": "local", "title": "zsh #1", "active": true}
      ]
    }"#;
    let legacy = parse_sessions_state(legacy_json)?;
    assert_eq!(legacy.sessions.len(), 1);
    assert_eq!(legacy.sessions[0].custom_buddy_id, None);

    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();
    let s1 = runtime.spawn_local_session("pack-session".into(), None)?;
    let frame = owo_mux_core::CustomSpriteGrid::new(2, 2, vec![255u8; 16])?;
    let character = std::sync::Arc::new(owo_mux_core::CustomBuddyCharacter::new(
        "pack:retro-pack:pixel-pal".into(),
        "Pixel Pal".into(),
        vec![frame.clone()],
        vec![frame.clone()],
        vec![frame.clone()],
        vec![frame],
    ));
    buddies.set_custom_character_override(s1, character);

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    assert_eq!(
        captured.sessions[0].custom_buddy_id.as_deref(),
        Some("pack:retro-pack:pixel-pal")
    );
    let serialized = serialize_sessions_state(&captured);
    assert!(serialized.contains("\"custom_buddy_id\":\"pack:retro-pack:pixel-pal\""));
    let reparsed = parse_sessions_state(&serialized)?;
    assert_eq!(
        reparsed.sessions[0].custom_buddy_id.as_deref(),
        Some("pack:retro-pack:pixel-pal")
    );

    let invalid_custom_json = r#"{
      "version": 1,
      "sessions": [
        {"host_id": "local", "title": "bad", "custom_buddy_id": "../evil", "active": false}
      ]
    }"#;
    let reparsed_invalid = parse_sessions_state(invalid_custom_json)?;
    assert_eq!(reparsed_invalid.sessions[0].custom_buddy_id, None);
    Ok(())
}

#[test]
fn restart_round_trip_persists_empty_folders_agent_profiles_cwds_ordering_and_migrates_legacy_flat_json()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy_flat_json = r#"{
      "version": 1,
      "sessions": [
        {"host_id": "local", "title": "zsh #1", "working_directory": "/work/repo", "active": true}
      ]
    }"#;
    let migrated = parse_sessions_state(legacy_flat_json)?;
    assert!(migrated.folders.is_empty());
    assert_eq!(migrated.sidebar_mode, SidebarMode::Expanded);
    assert_eq!(migrated.sessions.len(), 1);
    assert_eq!(migrated.sessions[0].folder_id, None);
    assert_eq!(migrated.sessions[0].agent_profile, None);

    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let devbox_id = HostId::new("devbox");
    let s1 = runtime.spawn_local_session("claude #1".into(), Some("/work/api".into()))?;
    let s2 = runtime.spawn_local_session("codex #2".into(), Some("/work/web".into()))?;
    runtime.set_session_agent_profile(s1, Some("claude".into()))?;
    runtime.set_session_agent_profile(s2, Some("codex".into()))?;

    let active_folder = runtime.group_sessions_into_folder(s2, s1, "Active")?;
    assert!(runtime.set_session_folder(s2, None)?);
    let empty_collapsed = runtime.create_folder("Empty Collapsed")?;
    runtime.set_folder_collapsed(&empty_collapsed.id, true)?;
    let empty_expanded = runtime.create_folder("Empty Expanded")?;
    assert_eq!(runtime.controller().folders().len(), 3);

    let pending_remote = vec![PersistedSession {
        host_id: devbox_id.clone(),
        title: "agy-remote".into(),
        user_named: false,
        working_directory: Some("/srv/work".into()),
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: false,
        tmux_pane_id: Some("%9".into()),
        folder_id: Some(active_folder.id.clone()),
        agent_profile: Some("agy".into()),
        webview: None,
        built_in_webview: None,
        is_helper: false,
    }];

    let captured =
        capture_persisted_sessions(runtime.controller(), &buddies, &pending_remote, |_| None)
            .with_sidebar_mode(SidebarMode::Condensed);

    let temp_dir = TempDirGuard::new("sticky-restart")?;
    let state_path = temp_dir.path().join("private").join("sessions.json");
    save_sessions_state_atomic(&state_path, &captured)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::metadata(&state_path)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = fs::metadata(state_path.parent().ok_or("missing parent")?)?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    let reloaded = load_sessions_state(&state_path)?.ok_or("expected persisted sessions")?;
    assert_eq!(reloaded.sidebar_mode, SidebarMode::Condensed);
    assert_eq!(
        reloaded
            .folders
            .iter()
            .map(|f| (f.id.as_str(), f.name.as_str(), f.collapsed))
            .collect::<Vec<_>>(),
        vec![
            (active_folder.id.as_str(), "Active", false),
            (empty_collapsed.id.as_str(), "Empty Collapsed", true),
            (empty_expanded.id.as_str(), "Empty Expanded", false),
        ]
    );
    assert_eq!(reloaded.sessions.len(), 3);
    assert_eq!(
        reloaded.sessions[0].agent_profile.as_deref(),
        Some("claude")
    );
    assert_eq!(
        reloaded.sessions[0].working_directory.as_deref(),
        Some("/work/api")
    );
    assert_eq!(reloaded.sessions[1].agent_profile.as_deref(), Some("codex"));
    assert_eq!(reloaded.sessions[1].folder_id, None);
    assert_eq!(reloaded.sessions[2].agent_profile.as_deref(), Some("agy"));
    assert_eq!(
        reloaded.sessions[2].folder_id.as_deref(),
        Some(active_folder.id.as_str())
    );

    let mut restarted = build_sim_runtime()?;
    let mut restarted_buddies = BuddyStateController::new();
    restarted.restore_folders(reloaded.folders.clone());
    assert_eq!(restarted.controller().folders().len(), 3);
    for entry in &reloaded.sessions {
        let sid = if entry.host_id == devbox_id {
            restarted.adopt_session(
                &devbox_id,
                entry.title.clone(),
                entry.working_directory.clone(),
            )?
        } else {
            restarted.spawn_local_session(entry.title.clone(), entry.working_directory.clone())?
        };
        apply_restored_session_metadata(&mut restarted, &mut restarted_buddies, sid, entry)?;
    }

    let sessions = restarted.controller().sessions();
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[0].agent_profile.as_deref(), Some("claude"));
    assert_eq!(
        sessions[0].folder_id.as_deref(),
        Some(active_folder.id.as_str())
    );
    assert_eq!(sessions[1].agent_profile.as_deref(), Some("codex"));
    assert_eq!(sessions[1].folder_id, None);
    assert_eq!(sessions[2].agent_profile.as_deref(), Some("agy"));
    assert_eq!(
        sessions[2].folder_id.as_deref(),
        Some(active_folder.id.as_str())
    );
    Ok(())
}

#[test]
fn sessions_state_fails_closed_on_oversized_excessive_counts_bad_ids_and_symlinks()
-> Result<(), Box<dyn std::error::Error>> {
    let oversized_input = format!(
        "{{\"version\":1,\"sessions\":[{{\"host_id\":\"local\",\"title\":\"{}\",\"active\":false}}]}}",
        "a".repeat(MAX_SESSIONS_STATE_BYTES + 16)
    );
    assert!(matches!(
        parse_sessions_state(&oversized_input),
        Err(SessionPersistenceError::Parse(_))
    ));

    let too_many_folders_entries: Vec<String> = (0..=MAX_PERSISTED_FOLDERS)
        .map(|i| format!("{{\"id\":\"folder-{i}\",\"name\":\"F{i}\",\"collapsed\":false}}"))
        .collect();
    let too_many_folders_json = format!(
        "{{\"version\":1,\"folders\":[{}],\"sessions\":[]}}",
        too_many_folders_entries.join(",")
    );
    assert!(matches!(
        parse_sessions_state(&too_many_folders_json),
        Err(SessionPersistenceError::Parse(_))
    ));

    let too_many_sessions_entries: Vec<String> = (0..=MAX_PERSISTED_SESSIONS)
        .map(|i| format!("{{\"host_id\":\"local\",\"title\":\"s-{i}\",\"active\":false}}"))
        .collect();
    let too_many_sessions_json = format!(
        "{{\"version\":1,\"sessions\":[{}]}}",
        too_many_sessions_entries.join(",")
    );
    assert!(matches!(
        parse_sessions_state(&too_many_sessions_json),
        Err(SessionPersistenceError::Parse(_))
    ));

    let long_folder_id = "f".repeat(MAX_FOLDER_ID_BYTES + 1);
    let long_folder_id_json = format!(
        "{{\"version\":1,\"folders\":[{{\"id\":\"{long_folder_id}\",\"name\":\"Ok\",\"collapsed\":false}}],\"sessions\":[]}}"
    );
    assert!(matches!(
        parse_sessions_state(&long_folder_id_json),
        Err(SessionPersistenceError::Parse(_))
    ));

    let control_folder_id_json = r#"{"version":1,"folders":[{"id":"folder-\u0007","name":"Ok","collapsed":false}],"sessions":[]}"#;
    assert!(matches!(
        parse_sessions_state(control_folder_id_json),
        Err(SessionPersistenceError::Parse(_))
    ));

    let bad_agent_type_json = r#"{"version":1,"sessions":[{"host_id":"local","title":"s","agent_profile":42,"active":false}]}"#;
    assert!(matches!(
        parse_sessions_state(bad_agent_type_json),
        Err(SessionPersistenceError::Parse(_))
    ));

    let unsafe_agent_id_json = r#"{"version":1,"sessions":[{"host_id":"local","title":"s","agent_profile":"../evil","active":false}]}"#;
    let sanitized = parse_sessions_state(unsafe_agent_id_json)?;
    assert_eq!(sanitized.sessions[0].agent_profile, None);

    let temp_dir = TempDirGuard::new("fail-closed")?;
    let oversized_path = temp_dir.path().join("oversized.json");
    fs::write(&oversized_path, vec![b' '; MAX_SESSIONS_STATE_BYTES + 1])?;
    assert!(matches!(
        load_sessions_state(&oversized_path),
        Err(SessionPersistenceError::Parse(_))
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_target = temp_dir.path().join("real.json");
        fs::write(&real_target, "{\"version\":1,\"sessions\":[]}\n")?;
        let symlink_path = temp_dir.path().join("sessions.json");
        symlink(&real_target, &symlink_path)?;
        assert!(matches!(
            load_sessions_state(&symlink_path),
            Err(SessionPersistenceError::Io { .. })
        ));
        assert!(matches!(
            save_sessions_state_atomic(&symlink_path, &PersistedSessionsState::default()),
            Err(SessionPersistenceError::Io { .. })
        ));
    }

    Ok(())
}

#[test]
fn adopted_pty_session_persists_with_prior_title_while_pure_external_session_is_omitted()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let pty_id = runtime.spawn_local_session("Original Shell".into(), Some("/work/app".into()))?;
    runtime.adopt_external_app_session(
        pty_id,
        "Docked GUI".into(),
        owo_mux_core::ExternalAppTarget::new(
            Some("com.example.gui".into()),
            Some("Docked GUI".into()),
            Some(9100),
            None,
        )?,
        None,
    )?;
    let _pure_ext = runtime.register_external_app_session(
        "Standalone".into(),
        owo_mux_core::ExternalAppTarget::new(None, Some("Standalone".into()), Some(9101), None)?,
        None,
    )?;

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    assert_eq!(captured.sessions.len(), 1);
    assert_eq!(captured.sessions[0].title, "Original Shell");
    assert_eq!(
        captured.sessions[0].working_directory.as_deref(),
        Some("/work/app")
    );
    Ok(())
}

#[test]
fn user_named_session_title_survives_osc_title_and_restart_round_trip()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy = parse_sessions_state(
        r#"{"version": 1, "sessions": [{"host_id": "local", "title": "zsh", "active": true}]}"#,
    )?;
    assert!(!legacy.sessions[0].user_named);

    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    let named = runtime.spawn_local_session("zsh".into(), None)?;
    let unnamed = runtime.spawn_local_session("zsh".into(), None)?;
    runtime.rename_session(named, "Auth Refactor".into())?;
    for id in [named, unnamed] {
        runtime
            .session_backend_mut()
            .push_output(id, b"\x1b]2;claude\x07".to_vec())?;
    }
    runtime.pump_events()?;
    let title_of = |rt: &SimRuntime, id: SessionId| {
        rt.controller()
            .session(id)
            .map(|s| (s.title.clone(), s.user_named))
    };
    assert_eq!(
        title_of(&runtime, named),
        Some(("Auth Refactor".into(), true))
    );
    assert_eq!(title_of(&runtime, unnamed), Some(("claude".into(), false)));

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    let serialized = serialize_sessions_state(&captured);
    assert!(serialized.contains("\"user_named\":true"));
    let reparsed = parse_sessions_state(&serialized)?;
    let restored_entry = reparsed
        .sessions
        .iter()
        .find(|entry| entry.title == "Auth Refactor")
        .ok_or("user-named Session missing from sessions.json")?;
    assert!(restored_entry.user_named);

    let mut restarted = build_sim_runtime()?;
    let mut restarted_buddies = BuddyStateController::new();
    let restored = restarted.spawn_local_session(restored_entry.title.clone(), None)?;
    apply_restored_session_metadata(
        &mut restarted,
        &mut restarted_buddies,
        restored,
        restored_entry,
    )?;
    restarted
        .session_backend_mut()
        .push_output(restored, b"\x1b]2;codex\x07".to_vec())?;
    restarted.pump_events()?;
    assert_eq!(
        title_of(&restarted, restored),
        Some(("Auth Refactor".into(), true))
    );
    Ok(())
}

#[test]
fn webview_sessions_persist_round_trip_and_drop_invalid_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let buddies = BuddyStateController::new();
    runtime.spawn_local_session("zsh".into(), None)?;
    let jobs =
        owo_mux_core::OwOUiWebViewTarget::new(owo_mux_core::OwOUiSurface::Print, Some("jobs"))?;
    let mux = owo_mux_core::OwOUiWebViewTarget::new(owo_mux_core::OwOUiSurface::Mux, None)?;
    runtime.open_webview_session(jobs.clone())?;
    runtime.open_webview_session(mux.clone())?;

    let captured = capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    let webviews: Vec<_> = captured
        .sessions
        .iter()
        .map(|s| s.webview.clone())
        .collect();
    assert_eq!(webviews, vec![None, Some(jobs), Some(mux)]);
    assert!(captured.sessions[2].active);

    let reparsed = parse_sessions_state(&serialize_sessions_state(&captured))?;
    assert_eq!(reparsed, captured);

    for bad in [
        r#"{"surface":"admin","path":null}"#,
        r#"{"surface":"print","path":"../x"}"#,
        r#""print""#,
    ] {
        let doc = format!(
            r#"{{"version":1,"sessions":[{{"host_id":"local","title":"bad","webview":{bad}}},{{"host_id":"local","title":"keep"}}]}}"#
        );
        let parsed = parse_sessions_state(&doc)?;
        let titles: Vec<&str> = parsed.sessions.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["keep"], "kept invalid webview {bad}");
    }
    let legacy =
        parse_sessions_state(r#"{"version":1,"sessions":[{"host_id":"local","title":"x"}]}"#)?;
    assert_eq!(legacy.sessions[0].webview, None);
    assert_eq!(legacy.sessions[0].built_in_webview, None);

    runtime.open_built_in_webview_session(owo_mux_core::MuxBuiltInSurface::SessionTracker)?;
    let captured_built_in =
        capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None);
    assert_eq!(
        captured_built_in
            .sessions
            .last()
            .and_then(|s| s.built_in_webview),
        Some(owo_mux_core::MuxBuiltInSurface::SessionTracker)
    );
    let reparsed_built_in = parse_sessions_state(&serialize_sessions_state(&captured_built_in))?;
    assert_eq!(reparsed_built_in, captured_built_in);

    let invalid_built_in = parse_sessions_state(
        r#"{"version":1,"sessions":[{"host_id":"local","title":"bad","built_in_webview":"unknown"},{"host_id":"local","title":"keep"}]}"#,
    )?;
    assert_eq!(invalid_built_in.sessions.len(), 1);
    assert_eq!(invalid_built_in.sessions[0].title, "keep");
    Ok(())
}

#[test]
fn sessions_state_enforces_0700_owo_and_mux_dirs_0600_file_and_legacy_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let home = std::env::temp_dir().join(format!(
        "owo-mux-sessions-migrate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&home);
    let canonical = default_sessions_state_path(&home);
    let legacy = home.join(owo_mux_core::LEGACY_SESSIONS_STATE_RELATIVE_PATH);

    let legacy_state = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: HostId::new("local"),
            title: "Legacy Session".into(),
            user_named: true,
            working_directory: Some("/tmp".into()),
            linked_ticket_id: None,
            buddy_species: Some(BuddySpecies::Pincer),
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: true,
            tmux_pane_id: None,
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }],
        ..PersistedSessionsState::default()
    };
    save_sessions_state_atomic(&legacy, &legacy_state)?;

    assert!(!canonical.exists());
    let loaded_from_legacy = load_sessions_state(&canonical)?;
    assert_eq!(loaded_from_legacy, Some(legacy_state));

    let owo_dir = home.join("Library/Application Support/owo");
    fs::create_dir_all(&owo_dir)?;
    fs::set_permissions(&owo_dir, fs::Permissions::from_mode(0o755))?;

    let migrated_state = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: HostId::new("local"),
            title: "Canonical Session".into(),
            user_named: true,
            working_directory: Some("/tmp".into()),
            linked_ticket_id: None,
            buddy_species: Some(BuddySpecies::Neko),
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: true,
            tmux_pane_id: None,
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }],
        ..PersistedSessionsState::default()
    };
    save_sessions_state_atomic(&canonical, &migrated_state)?;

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

    assert_eq!(load_sessions_state(&canonical)?, Some(migrated_state));

    let symlink_home = home.join("symlink-home");
    let app_support = symlink_home.join("Library/Application Support");
    fs::create_dir_all(&app_support)?;
    let decoy = symlink_home.join("decoy");
    fs::create_dir_all(&decoy)?;
    std::os::unix::fs::symlink(&decoy, app_support.join("owo"))?;
    let symlink_canonical = default_sessions_state_path(&symlink_home);
    assert!(
        save_sessions_state_atomic(&symlink_canonical, &PersistedSessionsState::default()).is_err()
    );

    let _ = fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn session_persistence_round_trips_is_helper_and_defaults_missing_field_to_false()
-> Result<(), Box<dyn std::error::Error>> {
    let state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: HostId::new("local"),
                title: "OwO Helper".into(),
                user_named: true,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: Some("claude".into()),
                webview: None,
                built_in_webview: None,
                is_helper: true,
            },
            PersistedSession {
                host_id: HostId::new("local"),
                title: "worker".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        ..PersistedSessionsState::default()
    };

    let serialized = serialize_sessions_state(&state);
    assert!(serialized.contains("\"is_helper\":true"));
    let parsed = parse_sessions_state(&serialized)?;
    assert_eq!(parsed, state);

    let legacy_json = r#"{"version":1,"sidebar_mode":"expanded","sessions":[{"host_id":"local","title":"legacy","working_directory":null,"linked_ticket_id":null,"buddy_species":null,"buddy_icon":null,"buddy_note":null,"active":true,"tmux_pane_id":null,"folder_id":null}]}"#;
    let legacy_parsed = parse_sessions_state(legacy_json)?;
    assert_eq!(legacy_parsed.sessions.len(), 1);
    assert!(!legacy_parsed.sessions[0].is_helper);

    Ok(())
}

#[test]
fn apply_restored_session_metadata_recovers_clobbered_bare_hostname_title_from_working_directory()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddyStateController::new();

    let s_with_cwd = runtime.spawn_local_session(
        "constdealserrno.attlocal.net".into(),
        Some("/Users/chris/owo-mux".into()),
    )?;
    let persisted_with_cwd = PersistedSession {
        host_id: HostId::new("local"),
        title: "constdealserrno.attlocal.net".into(),
        user_named: false,
        working_directory: Some("/Users/chris/owo-mux".into()),
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: true,
        tmux_pane_id: None,
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };
    apply_restored_session_metadata(&mut runtime, &mut buddies, s_with_cwd, &persisted_with_cwd)?;
    let restored_with_cwd = runtime
        .controller()
        .session(s_with_cwd)
        .ok_or("missing restored session")?;
    assert_eq!(restored_with_cwd.title, "owo-mux");
    assert!(!restored_with_cwd.user_named);

    let s_home_only =
        runtime.spawn_local_session("constdealserrno.attlocal.net".into(), Some("/Users/chris".into()))?;
    let persisted_home_only = PersistedSession {
        host_id: HostId::new("local"),
        title: "constdealserrno.attlocal.net".into(),
        user_named: false,
        working_directory: Some("/Users/chris".into()),
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active: false,
        tmux_pane_id: None,
        folder_id: None,
        agent_profile: None,
        webview: None,
        built_in_webview: None,
        is_helper: false,
    };
    apply_restored_session_metadata(&mut runtime, &mut buddies, s_home_only, &persisted_home_only)?;
    let restored_home_only = runtime
        .controller()
        .session(s_home_only)
        .ok_or("missing home-only restored session")?;
    assert_ne!(restored_home_only.title, "constdealserrno.attlocal.net");
    assert!(!restored_home_only.user_named);

    Ok(())
}
