use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    BuddyId, DetectedAgentKind, ExternalAppTarget, HostId, MuxBuiltInSurface, Session,
    SessionFolder, SessionId, SessionStatus, SessionTelemetry, WORKSPACE_PRESET_SCHEMA_VERSION,
    WorkspacePreset, WorkspacePresetError, WorkspacePresetSession, delete_workspace_preset,
    list_workspace_presets, load_workspace_preset, parse_workspace_preset_toml, plan_preset_launch,
    resolve_workspace_preset_sessions, save_workspace_preset, serialize_workspace_preset_toml,
    snapshot_workspace_preset, validate_workspace_preset_slug,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempWorkspacesDir {
    root: PathBuf,
}

impl TempWorkspacesDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let parent = std::env::var_os("OWO_MUX_TEST_TMP_ROOT")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let root = parent.join(format!("owo-presets-test-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn workspaces_dir(&self) -> PathBuf {
        self.root.join("workspaces")
    }
}

impl Drop for TempWorkspacesDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn make_session(
    id: u64,
    title: &str,
    host: &str,
    folder_id: Option<&str>,
    cwd: Option<&str>,
    agent_profile: Option<&str>,
) -> Session {
    Session {
        id: SessionId::new(id),
        title: title.into(),
        host_id: HostId::new(host),
        working_directory: cwd.map(str::to_string),
        status: SessionStatus::Running,
        indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
        error_message: None,
        buddy_id: BuddyId::new(id),
        linked_ticket_id: None,
        unread_attention: false,
        telemetry: SessionTelemetry::default(),
        detected_agent: DetectedAgentKind::default(),
        agent_session_id: None,
        agent_profile: agent_profile.map(str::to_string),
        folder_id: folder_id.map(str::to_string),
        external_app: None,
        adopted_prior_title: None,
        user_named: true,
        webview: None,
        built_in_webview: None,
        is_helper: false,
        pty_exited: false,
    }
}

#[test]
fn toml_parse_and_round_trip_preserves_all_fields_and_default_host() -> Result<(), Box<dyn std::error::Error>> {
    let raw = r#"
schema_version = 1
label = "All Workspaces"
include = [
    "owo",
    "wsd",
]

[[sessions]]
folder = "OwO"
title = "Spec"
host = "mini"
cwd = "/Volumes/Data/Office/OwO/owo-spec"
agent = "agy"

[[sessions]]
title = "Scratch"
"#;

    let parsed = parse_workspace_preset_toml("all", raw)?;
    assert_eq!(parsed.slug, "all");
    assert_eq!(parsed.schema_version, WORKSPACE_PRESET_SCHEMA_VERSION);
    assert_eq!(parsed.label, "All Workspaces");
    assert_eq!(parsed.include, vec!["owo", "wsd"]);
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.sessions[0].folder.as_deref(), Some("OwO"));
    assert_eq!(parsed.sessions[0].title, "Spec");
    assert_eq!(parsed.sessions[0].host, "mini");
    assert_eq!(
        parsed.sessions[0].cwd.as_deref(),
        Some("/Volumes/Data/Office/OwO/owo-spec")
    );
    assert_eq!(parsed.sessions[0].agent.as_deref(), Some("agy"));
    assert_eq!(parsed.sessions[1].folder, None);
    assert_eq!(parsed.sessions[1].title, "Scratch");
    assert_eq!(parsed.sessions[1].host, "local");
    assert_eq!(parsed.sessions[1].cwd, None);
    assert_eq!(parsed.sessions[1].agent, None);

    let serialized = serialize_workspace_preset_toml(&parsed)?;
    let reparsed = parse_workspace_preset_toml("all", &serialized)?;
    assert_eq!(reparsed, parsed);
    Ok(())
}

#[test]
fn rejects_invalid_slugs_schema_and_malformed_toml() {
    for bad in ["", "All", "-leading", "_leading", "../escape", "a/b", "with space"] {
        assert!(
            matches!(
                validate_workspace_preset_slug(bad),
                Err(WorkspacePresetError::InvalidSlug { .. })
            ),
            "expected slug `{bad}` to be rejected"
        );
    }

    let bad_schema = "schema_version = 2\nlabel = \"Future\"\n";
    assert!(matches!(
        parse_workspace_preset_toml("future", bad_schema),
        Err(WorkspacePresetError::Validation { field, .. }) if field == "schema_version"
    ));

    let missing_title = "schema_version = 1\n[[sessions]]\nfolder = \"OwO\"\n";
    assert!(matches!(
        parse_workspace_preset_toml("bad", missing_title),
        Err(WorkspacePresetError::Parse { .. })
    ));

    let unknown_key = "schema_version = 1\nfoo = \"bar\"\n";
    assert!(matches!(
        parse_workspace_preset_toml("bad", unknown_key),
        Err(WorkspacePresetError::Parse { .. })
    ));
}

#[test]
fn save_list_and_load_presets_enforce_private_permissions() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempWorkspacesDir::new("perms")?;
    let dir = temp.workspaces_dir();

    // Missing directory lists cleanly as empty.
    assert!(list_workspace_presets(&dir)?.is_empty());

    let owo = WorkspacePreset {
        slug: "owo".into(),
        schema_version: 1,
        label: "OwO".into(),
        include: vec![],
        sessions: vec![WorkspacePresetSession {
            folder: Some("OwO".into()),
            title: "Spec".into(),
            host: "mini".into(),
            cwd: Some("/Volumes/Data/Office/OwO/owo-spec".into()),
            agent: Some("agy".into()),
        }],
    };
    let path = save_workspace_preset(&dir, "owo", &owo)?;
    assert_eq!(path, dir.join("owo.toml"));

    #[cfg(unix)]
    {
        let dir_mode = fs::metadata(&dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "workspaces dir must be 0700");
        let file_mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "preset file must be 0600");
    }

    // Hidden dotfiles and non-TOML files are ignored by list_workspace_presets.
    fs::write(dir.join(".DS_Store"), b"ignored")?;
    fs::write(dir.join("README.md"), b"ignored")?;

    let loaded = load_workspace_preset(&dir, "owo")?;
    assert_eq!(loaded, owo);
    let listed = list_workspace_presets(&dir)?;
    assert_eq!(listed, vec![owo]);
    Ok(())
}

#[test]
fn resolve_nested_includes_deduplicates_preserving_first_seen_order() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempWorkspacesDir::new("includes")?;
    let dir = temp.workspaces_dir();

    save_workspace_preset(
        &dir,
        "base",
        &WorkspacePreset {
            slug: "base".into(),
            schema_version: 1,
            label: "Base".into(),
            include: vec![],
            sessions: vec![WorkspacePresetSession {
                folder: Some("OwO".into()),
                title: "Spec".into(),
                host: "mini".into(),
                cwd: Some("/first/spec".into()),
                agent: Some("agy".into()),
            }],
        },
    )?;

    save_workspace_preset(
        &dir,
        "owo",
        &WorkspacePreset {
            slug: "owo".into(),
            schema_version: 1,
            label: "OwO".into(),
            include: vec!["base".into()],
            sessions: vec![
                // Duplicate of base's (OwO, Spec, mini) -> must be skipped in favor of first-seen.
                WorkspacePresetSession {
                    folder: Some("OwO".into()),
                    title: "Spec".into(),
                    host: "mini".into(),
                    cwd: Some("/second/spec".into()),
                    agent: Some("claude".into()),
                },
                WorkspacePresetSession {
                    folder: Some("OwO".into()),
                    title: "Mux".into(),
                    host: "mini".into(),
                    cwd: Some("/Volumes/Data/Office/OwO/owo-mux".into()),
                    agent: Some("agy".into()),
                },
            ],
        },
    )?;

    save_workspace_preset(
        &dir,
        "wsd",
        &WorkspacePreset {
            slug: "wsd".into(),
            schema_version: 1,
            label: "WSD".into(),
            include: vec![],
            sessions: vec![WorkspacePresetSession {
                folder: Some("WSD".into()),
                title: "wsd".into(),
                host: "wsd-box".into(),
                cwd: None,
                agent: None,
            }],
        },
    )?;

    save_workspace_preset(
        &dir,
        "all",
        &WorkspacePreset {
            slug: "all".into(),
            schema_version: 1,
            label: "All Workspaces".into(),
            include: vec!["owo".into(), "wsd".into()],
            sessions: vec![
                // Same title on a different host -> distinct entry, kept.
                WorkspacePresetSession {
                    folder: Some("OwO".into()),
                    title: "Spec".into(),
                    host: "local".into(),
                    cwd: None,
                    agent: None,
                },
            ],
        },
    )?;

    let resolved = resolve_workspace_preset_sessions(&dir, "all")?;
    assert_eq!(resolved.len(), 4);
    assert_eq!(resolved[0].title, "Spec");
    assert_eq!(resolved[0].host, "mini");
    assert_eq!(resolved[0].cwd.as_deref(), Some("/first/spec"));
    assert_eq!(resolved[1].title, "Mux");
    assert_eq!(resolved[2].title, "wsd");
    assert_eq!(resolved[2].host, "wsd-box");
    assert_eq!(resolved[3].title, "Spec");
    assert_eq!(resolved[3].host, "local");
    Ok(())
}

#[test]
fn resolve_rejects_include_cycles_and_missing_includes() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempWorkspacesDir::new("cycles")?;
    let dir = temp.workspaces_dir();

    save_workspace_preset(
        &dir,
        "a",
        &WorkspacePreset {
            slug: "a".into(),
            schema_version: 1,
            label: "A".into(),
            include: vec!["b".into()],
            sessions: vec![],
        },
    )?;
    save_workspace_preset(
        &dir,
        "b",
        &WorkspacePreset {
            slug: "b".into(),
            schema_version: 1,
            label: "B".into(),
            include: vec!["a".into()],
            sessions: vec![],
        },
    )?;

    let cycle_err = resolve_workspace_preset_sessions(&dir, "a")
        .err()
        .ok_or("expected cycle error")?;
    assert_eq!(
        cycle_err,
        WorkspacePresetError::IncludeCycle {
            chain: vec!["a".into(), "b".into(), "a".into()]
        }
    );

    save_workspace_preset(
        &dir,
        "dangling",
        &WorkspacePreset {
            slug: "dangling".into(),
            schema_version: 1,
            label: "Dangling".into(),
            include: vec!["nonexistent".into()],
            sessions: vec![],
        },
    )?;

    let missing_err = resolve_workspace_preset_sessions(&dir, "dangling")
        .err()
        .ok_or("expected missing include error")?;
    assert_eq!(
        missing_err,
        WorkspacePresetError::MissingInclude {
            parent_slug: "dangling".into(),
            include_slug: "nonexistent".into(),
        }
    );
    Ok(())
}

#[test]
fn rejects_traversal_and_symlinks() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempWorkspacesDir::new("security")?;
    let traversal_dir = temp.root.join("sub").join("..").join("workspaces");
    assert!(matches!(
        list_workspace_presets(&traversal_dir),
        Err(WorkspacePresetError::InvalidPath { .. })
    ));
    assert!(matches!(
        load_workspace_preset(&traversal_dir, "owo"),
        Err(WorkspacePresetError::InvalidPath { .. })
    ));

    #[cfg(unix)]
    {
        let dir = temp.workspaces_dir();
        fs::create_dir_all(&dir)?;
        let outside = temp.root.join("outside.toml");
        fs::write(&outside, "schema_version = 1\nlabel = \"Outside\"\n")?;
        symlink(&outside, dir.join("evil.toml"))?;

        assert!(matches!(
            load_workspace_preset(&dir, "evil"),
            Err(WorkspacePresetError::InvalidPath { .. })
        ));
        assert!(matches!(
            list_workspace_presets(&dir),
            Err(WorkspacePresetError::InvalidPath { .. })
        ));
        assert!(matches!(
            save_workspace_preset(
                &dir,
                "evil",
                &WorkspacePreset {
                    slug: "evil".into(),
                    schema_version: 1,
                    label: "Evil".into(),
                    include: vec![],
                    sessions: vec![],
                }
            ),
            Err(WorkspacePresetError::InvalidPath { .. })
        ));

        let real_dir = temp.root.join("real-workspaces");
        fs::create_dir_all(&real_dir)?;
        let symlink_dir = temp.root.join("symlink-workspaces");
        symlink(&real_dir, &symlink_dir)?;
        assert!(matches!(
            list_workspace_presets(&symlink_dir),
            Err(WorkspacePresetError::InvalidPath { .. })
        ));
    }
    Ok(())
}

#[test]
fn plan_preset_launch_is_idempotent_and_skips_existing_folders_and_sessions() {
    let existing_folders = vec![SessionFolder {
        id: "folder-1".into(),
        name: "OwO".into(),
        collapsed: false,
    }];
    let existing_sessions = vec![make_session(
        1,
        "Spec",
        "mini",
        Some("folder-1"),
        Some("/Volumes/Data/Office/OwO/owo-spec"),
        Some("agy"),
    )];

    let resolved = vec![
        WorkspacePresetSession {
            folder: Some("OwO".into()),
            title: "Spec".into(),
            host: "mini".into(),
            cwd: Some("/Volumes/Data/Office/OwO/owo-spec".into()),
            agent: Some("agy".into()),
        },
        WorkspacePresetSession {
            folder: Some("OwO".into()),
            title: "Mux".into(),
            host: "mini".into(),
            cwd: Some("/Volumes/Data/Office/OwO/owo-mux".into()),
            agent: Some("agy".into()),
        },
        WorkspacePresetSession {
            folder: Some("WSD".into()),
            title: "wsd".into(),
            host: "wsd-box".into(),
            cwd: None,
            agent: None,
        },
    ];

    let plan = plan_preset_launch(&existing_folders, &existing_sessions, &resolved);
    assert_eq!(plan.folders_to_create, vec!["WSD"]);
    assert_eq!(plan.skipped_sessions, 1);
    assert_eq!(plan.sessions_to_spawn.len(), 2);
    assert_eq!(plan.sessions_to_spawn[0].title, "Mux");
    assert_eq!(plan.sessions_to_spawn[1].title, "wsd");

    // Re-running once all folders & sessions exist produces a no-op plan.
    let all_folders = vec![
        existing_folders[0].clone(),
        SessionFolder {
            id: "folder-2".into(),
            name: "WSD".into(),
            collapsed: false,
        },
    ];
    let all_sessions = vec![
        existing_sessions[0].clone(),
        make_session(2, "Mux", "mini", Some("folder-1"), None, Some("agy")),
        make_session(3, "wsd", "wsd-box", Some("folder-2"), None, None),
    ];
    let rerun = plan_preset_launch(&all_folders, &all_sessions, &resolved);
    assert!(rerun.folders_to_create.is_empty());
    assert!(rerun.sessions_to_spawn.is_empty());
    assert_eq!(rerun.skipped_sessions, 3);
}

#[test]
fn snapshot_workspace_preset_excludes_helper_webview_and_external_app_sessions() -> Result<(), Box<dyn std::error::Error>> {
    let folders = vec![SessionFolder {
        id: "folder-1".into(),
        name: "OwO".into(),
        collapsed: false,
    }];
    let mut helper = make_session(1, "OwO Helper", "local", None, None, Some("claude"));
    helper.is_helper = true;

    let mut webview = make_session(2, "Kanban", "local", None, None, None);
    webview.built_in_webview = Some(MuxBuiltInSurface::Kanban);

    let mut ext_app = make_session(3, "Preview", "local", None, None, None);
    ext_app.external_app = Some(ExternalAppTarget::new(
        Some("com.apple.Preview".into()),
        None,
        None,
        None,
    )?);

    let terminal = make_session(
        4,
        "Spec",
        "mini",
        Some("folder-1"),
        Some("/Volumes/Data/Office/OwO/owo-spec"),
        Some("agy"),
    );

    let preset = snapshot_workspace_preset(
        "default",
        "Default Workspace",
        &folders,
        &[helper, webview, ext_app, terminal],
    )?;
    assert_eq!(preset.slug, "default");
    assert_eq!(preset.label, "Default Workspace");
    assert_eq!(preset.sessions.len(), 1);
    assert_eq!(preset.sessions[0].folder.as_deref(), Some("OwO"));
    assert_eq!(preset.sessions[0].title, "Spec");
    assert_eq!(preset.sessions[0].host, "mini");
    assert_eq!(
        preset.sessions[0].cwd.as_deref(),
        Some("/Volumes/Data/Office/OwO/owo-spec")
    );
    assert_eq!(preset.sessions[0].agent.as_deref(), Some("agy"));
    Ok(())
}

#[test]
fn delete_workspace_preset_removes_regular_file_and_rejects_traversal_missing_or_symlink()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempWorkspacesDir::new("delete")?;
    let dir = temp.workspaces_dir();
    let preset = WorkspacePreset {
        slug: "owo-work".into(),
        schema_version: WORKSPACE_PRESET_SCHEMA_VERSION,
        label: "OwO Work".into(),
        include: vec![],
        sessions: vec![],
    };
    let saved_path = save_workspace_preset(&dir, "owo-work", &preset)?;
    assert!(saved_path.exists());

    let deleted_path = delete_workspace_preset(&dir, "owo-work")?;
    assert_eq!(deleted_path, saved_path);
    assert!(!saved_path.exists());

    assert!(matches!(
        delete_workspace_preset(&dir, "owo-work"),
        Err(WorkspacePresetError::NotFound { .. })
    ));
    assert!(matches!(
        delete_workspace_preset(&dir, "../escape"),
        Err(WorkspacePresetError::InvalidSlug { .. })
    ));
    let traversal_dir = temp.root.join("workspaces").join("..").join("workspaces");
    assert!(matches!(
        delete_workspace_preset(&traversal_dir, "owo-work"),
        Err(WorkspacePresetError::InvalidPath { .. })
    ));

    #[cfg(unix)]
    {
        let outside = temp.root.join("outside-delete.toml");
        fs::write(&outside, "schema_version = 1\nlabel = \"Outside\"\n")?;
        symlink(&outside, dir.join("evil-del.toml"))?;
        assert!(matches!(
            delete_workspace_preset(&dir, "evil-del"),
            Err(WorkspacePresetError::InvalidPath { .. })
        ));
        assert!(outside.exists());
    }
    Ok(())
}
