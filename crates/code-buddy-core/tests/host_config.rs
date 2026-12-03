use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use code_buddy_core::{
    CodeBuddyConfig, DEFAULT_CONTROL_PERSIST_SECS, DEFAULT_LOCAL_HOST_ID, DEFAULT_LOCAL_HOST_LABEL,
    DEFAULT_LOCAL_TMUX_SESSION, DEFAULT_LOCAL_TMUX_SOCKET, DEFAULT_PAUSE_AFTER_SECS,
    DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS, DEFAULT_TMUX_SESSION_NAME, HostConfigError, HostId, HostKind,
    LocalHostConfig, MAX_CONTROL_PATH_BYTES, RemoteHostConfig, add_remote_host_to_config_path,
    add_remote_host_to_toml, build_remote_tmux_command, build_ssh_control_args,
    default_control_socket_path, parse_mcp_config, parse_tickets_config,
    remove_remote_host_from_config_path, remove_remote_host_from_toml,
};

#[test]
fn parses_named_host_table_with_sensible_defaults_and_ignores_sibling_sections()
-> Result<(), HostConfigError> {
    let toml = r#"
        [tickets]
        repository = "constdecimalserrno/code-buddy"

        # Primary Dev Box build workstation
        [hosts.devbox]
        label = "Dev Box"
        ssh_alias = "devbox"
        local_forwards = ["1455:localhost:1455",]
        default_working_directory = "/workspace"
        drop_staging_dir = "/workspace/.tmp/custom-drops"
    "#;

    let cfg = CodeBuddyConfig::parse_toml(toml)?;
    assert_eq!(cfg.hosts.len(), 1);
    let devbox = &cfg.hosts[0];
    assert_eq!(devbox.id, HostId::new("devbox"));
    assert_eq!(devbox.label, "Dev Box");
    assert_eq!(devbox.ssh_alias, "devbox");
    assert_eq!(devbox.tmux_socket, None);
    assert_eq!(devbox.tmux_session, DEFAULT_TMUX_SESSION_NAME);
    assert!(devbox.adopt_existing_sessions);
    assert!(!devbox.compression);
    assert_eq!(devbox.control_persist_secs, DEFAULT_CONTROL_PERSIST_SECS);
    assert_eq!(
        devbox.server_alive_interval_secs,
        DEFAULT_SERVER_ALIVE_INTERVAL_SECS
    );
    assert_eq!(
        devbox.server_alive_count_max,
        DEFAULT_SERVER_ALIVE_COUNT_MAX
    );
    assert_eq!(devbox.pause_after_secs, DEFAULT_PAUSE_AFTER_SECS);
    assert_eq!(devbox.local_forwards, vec!["1455:localhost:1455"]);
    assert_eq!(
        devbox.default_working_directory.as_deref(),
        Some("/workspace")
    );
    assert_eq!(
        devbox.drop_staging_dir.as_deref(),
        Some("/workspace/.tmp/custom-drops")
    );

    let host = devbox.to_host();
    assert_eq!(host.id, HostId::new("devbox"));
    assert_eq!(host.label, "Dev Box");
    assert_eq!(
        host.kind,
        HostKind::RemoteSsh {
            alias: "devbox".into()
        }
    );
    assert!(host.is_lid_safe);
    Ok(())
}

#[test]
fn parses_array_of_hosts_tables_and_explicit_overrides() -> Result<(), HostConfigError> {
    let toml = r#"
        [[hosts]]
        id = "devbox"
        ssh_alias = "devbox"
        tmux_socket = "code-buddy"
        tmux_session = "work"
        adopt_existing_sessions = false
        compression = true
        control_persist_secs = 900
        server_alive_interval_secs = 20
        server_alive_count_max = 4
        pause_after_secs = 10
    "#;

    let cfg = CodeBuddyConfig::parse_toml(toml)?;
    assert_eq!(cfg.hosts.len(), 1);
    let devbox = &cfg.hosts[0];
    assert_eq!(devbox.label, "devbox");
    assert_eq!(devbox.tmux_socket.as_deref(), Some("code-buddy"));
    assert_eq!(devbox.tmux_session, "work");
    assert!(!devbox.adopt_existing_sessions);
    assert!(devbox.compression);
    assert_eq!(devbox.control_persist_secs, 900);
    assert_eq!(devbox.server_alive_interval_secs, 20);
    assert_eq!(devbox.server_alive_count_max, 4);
    assert_eq!(devbox.pause_after_secs, 10);
    assert_eq!(devbox.drop_staging_dir, None);
    Ok(())
}

#[test]
fn rejects_missing_fields_duplicates_unknown_keys_and_malformed_toml_values() {
    let missing_alias = r#"
        [hosts.devbox]
        label = "Dev Box"
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(missing_alias),
        Err(HostConfigError::MissingRequiredField {
            host_id: "devbox".into(),
            field: "ssh_alias",
        })
    );

    let duplicate_ids = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        [hosts.devbox]
        ssh_alias = "devbox2"
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(duplicate_ids),
        Err(HostConfigError::DuplicateHostId("devbox".into()))
    );

    let unknown_field = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        typo_key = true
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(unknown_field),
        Err(HostConfigError::UnknownField {
            host_id: "devbox".into(),
            field: "typo_key".into(),
        })
    );

    let duplicate_key = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        ssh_alias = "other"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(duplicate_key),
        Err(HostConfigError::Parse { .. })
    ));

    let id_override = r#"
        [hosts.devbox]
        id = "other"
        ssh_alias = "devbox"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(id_override),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_quotes = r#"
        [hosts.devbox]
        label = "Dev" "Box"
        ssh_alias = "devbox"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(bad_quotes),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_array = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        local_forwards = ["1455:localhost:1455", , "8080:localhost:8080"]
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(bad_array),
        Err(HostConfigError::Parse { .. })
    ));

    let zero_keepalive = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        server_alive_interval_secs = 0
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(zero_keepalive),
        Err(HostConfigError::InvalidField {
            field: "server_alive_interval_secs",
            ..
        })
    ));

    let relative_staging_dir = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        drop_staging_dir = "relative/drops"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(relative_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));

    let control_char_staging_dir =
        "[hosts.devbox]\nssh_alias = \"devbox\"\ndrop_staging_dir = \"/tmp/bad\\ndrop\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(control_char_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));

    let tab_staging_dir =
        "[hosts.devbox]\nssh_alias = \"devbox\"\ndrop_staging_dir = \"/tmp/bad\\tdrop\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(tab_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));
}

#[test]
fn missing_config_file_returns_empty_config_not_error() -> Result<(), HostConfigError> {
    let nonexistent = Path::new("/tmp/code-buddy-nonexistent-config-file-14.toml");
    let cfg = CodeBuddyConfig::load_from_path(nonexistent)?;
    assert!(cfg.hosts.is_empty());
    Ok(())
}

#[test]
fn builds_openssh_control_persist_args_prevents_socket_collisions_and_rejects_bad_paths()
-> Result<(), HostConfigError> {
    let mut host = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    host.local_forwards.push("1455:localhost:1455".into());

    let remote_cmd = build_remote_tmux_command(&host)?;
    assert!(remote_cmd.contains("/opt/homebrew/bin"));
    assert!(
        remote_cmd.contains("if tmux has-session 2>/dev/null; then exec tmux -C attach-session;")
    );

    let mut isolated = host.clone();
    isolated.tmux_socket = Some("code-buddy".into());
    let isolated_cmd = build_remote_tmux_command(&isolated)?;
    assert!(isolated_cmd.contains("exec tmux -L 'code-buddy' -C new-session -A -s 'code-buddy'"));

    let dot_host = RemoteHostConfig::new(HostId::new("devbox.1"), "DevBox Dot", "devbox")?;
    let flat_host = RemoteHostConfig::new(HostId::new("devbox1"), "DevBox Flat", "devbox")?;
    let edited_alias = RemoteHostConfig::new(HostId::new("devbox1"), "DevBox Flat", "devbox-alt")?;
    let dot_sock = default_control_socket_path(&dot_host);
    let flat_sock = default_control_socket_path(&flat_host);
    let edited_sock = default_control_socket_path(&edited_alias);
    assert_ne!(dot_sock, flat_sock);
    assert_ne!(flat_sock, edited_sock);
    assert!(dot_sock.to_string_lossy().len() <= MAX_CONTROL_PATH_BYTES);

    let args = build_ssh_control_args(&host, "/tmp/cb-devbox.sock", &remote_cmd)?;
    assert_eq!(args[0], "-T");
    assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", "ControlPath=/tmp/cb-devbox.sock"])
    );
    assert!(args.windows(2).any(|w| w == ["-o", "ControlPersist=600"]));
    assert!(args.windows(2).any(|w| {
        w == [
            "-o",
            &format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        ]
    }));
    assert!(args.windows(2).any(|w| w == ["-o", "Compression=no"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", "ServerAliveInterval=15"])
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", "ServerAliveCountMax=3"])
    );
    assert!(args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(!args.iter().any(|arg| arg.contains("ExitOnForwardFailure")));
    assert!(args.windows(2).any(|w| w == ["-L", "1455:localhost:1455"]));

    let too_long_path = format!("/tmp/{}.sock", "a".repeat(MAX_CONTROL_PATH_BYTES));
    assert!(matches!(
        build_ssh_control_args(&host, &too_long_path, &remote_cmd),
        Err(HostConfigError::InvalidField {
            field: "control_path",
            ..
        })
    ));

    let bad = RemoteHostConfig::new(HostId::new("evil"), "Evil", "-oProxyCommand=evil");
    assert!(matches!(
        bad,
        Err(HostConfigError::InvalidField {
            field: "ssh_alias",
            ..
        })
    ));
    Ok(())
}

#[test]
fn parses_local_section_resolves_defaults_and_filters_self_remote_host()
-> Result<(), HostConfigError> {
    let shared_toml = r#"
        [local]
        id = "devbox"
        label = "Dev Box"

        [hosts.devbox]
        label = "Dev Box"
        ssh_alias = "devbox"

        [hosts.local]
        label = "Local"
        ssh_alias = "local"
    "#;

    let cfg = CodeBuddyConfig::parse_toml(shared_toml)?;
    assert_eq!(
        cfg.local,
        Some(LocalHostConfig::new(HostId::new("devbox"), "Dev Box")?)
    );
    let resolved = cfg.resolved_local_host();
    assert_eq!(resolved.id, HostId::new("devbox"));
    assert_eq!(resolved.label, "Dev Box");
    let local_host = resolved.to_host();
    assert_eq!(local_host.kind, HostKind::Local);
    assert!(!local_host.is_lid_safe);

    assert_eq!(cfg.hosts.len(), 2);
    let effective: Vec<&HostId> = cfg
        .effective_remote_hosts()
        .into_iter()
        .map(|host| &host.id)
        .collect();
    assert_eq!(effective, vec![&HostId::new("local")]);

    let omitted = CodeBuddyConfig::parse_toml(
        r#"
        [hosts.local]
        ssh_alias = "local"
        [hosts.devbox]
        ssh_alias = "devbox"
        "#,
    )?;
    assert_eq!(omitted.local, None);
    let default_local = omitted.resolved_local_host();
    assert_eq!(DEFAULT_LOCAL_HOST_ID, "local");
    assert_eq!(DEFAULT_LOCAL_HOST_LABEL, "Local");
    assert_eq!(default_local.id, HostId::new("local"));
    assert_eq!(default_local.label, "Local");
    let effective_default: Vec<&HostId> = omitted
        .effective_remote_hosts()
        .into_iter()
        .map(|host| &host.id)
        .collect();
    assert_eq!(effective_default, vec![&HostId::new("devbox")]);

    let id_only = CodeBuddyConfig::parse_toml("[local]\nid = \"studio\"\n")?;
    assert_eq!(
        id_only.local,
        Some(LocalHostConfig::new(HostId::new("studio"), "studio")?)
    );

    let label_only = CodeBuddyConfig::parse_toml("[local]\nlabel = \"Work Laptop\"\n")?;
    assert_eq!(
        label_only.local,
        Some(LocalHostConfig::new(
            HostId::new(DEFAULT_LOCAL_HOST_ID),
            "Work Laptop"
        )?)
    );

    let empty_local = CodeBuddyConfig::parse_toml("[local]\n")?;
    assert_eq!(empty_local.local, Some(LocalHostConfig::default()));

    let quoted_local = CodeBuddyConfig::parse_toml("[\"local\"]\nid = \"devbox\"\n")?;
    assert_eq!(
        quoted_local.local,
        Some(LocalHostConfig::new(HostId::new("devbox"), "devbox")?)
    );
    Ok(())
}

#[test]
fn rejects_invalid_duplicate_or_unknown_local_section_entries() {
    let duplicate_section = r#"
        [local]
        id = "devbox"
        [local]
        id = "local"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(duplicate_section),
        Err(HostConfigError::Parse { .. })
    ));

    let array_local = r#"
        [[local]]
        id = "devbox"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(array_local),
        Err(HostConfigError::Parse { .. })
    ));

    let unknown_key = r#"
        [local]
        id = "devbox"
        ssh_alias = "devbox"
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(unknown_key),
        Err(HostConfigError::UnknownField {
            host_id: "local".into(),
            field: "ssh_alias".into(),
        })
    );

    let duplicate_key = r#"
        [local]
        id = "devbox"
        id = "local"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(duplicate_key),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_id = r#"
        [local]
        id = "bad host"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(bad_id),
        Err(HostConfigError::InvalidField { field: "id", .. })
    ));

    let empty_label = r#"
        [local]
        id = "devbox"
        label = "   "
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(empty_label),
        Err(HostConfigError::InvalidField { field: "label", .. })
    ));

    let leading_dash_id = r#"
        [local]
        id = "-devbox"
    "#;
    assert!(matches!(
        CodeBuddyConfig::parse_toml(leading_dash_id),
        Err(HostConfigError::InvalidField { field: "id", .. })
    ));

    let control_char_label = "[local]\nid = \"devbox\"\nlabel = \"Dev\\nBox\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(control_char_label),
        Err(HostConfigError::InvalidField { field: "label", .. })
    ));
}

#[test]
fn parses_local_persistent_tmux_defaults_overrides_and_rejects_invalid_values()
-> Result<(), HostConfigError> {
    let default_local = LocalHostConfig::default();
    assert!(default_local.persistent_tmux);
    assert_eq!(default_local.tmux_socket, DEFAULT_LOCAL_TMUX_SOCKET);
    assert_eq!(default_local.tmux_session, DEFAULT_LOCAL_TMUX_SESSION);

    let configured = CodeBuddyConfig::parse_toml(
        r#"
        [local]
        id = "local"
        label = "Local"
        persistent_tmux = false
        tmux_socket = "custom-local-sock"
        tmux_session = "custom-local-sess"
        "#,
    )?;
    let local = configured.resolved_local_host();
    assert!(!local.persistent_tmux);
    assert_eq!(local.tmux_socket, "custom-local-sock");
    assert_eq!(local.tmux_session, "custom-local-sess");

    let empty_socket = "[local]\ntmux_socket = \"\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(empty_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    let slash_socket = "[local]\ntmux_socket = \"bad/socket\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(slash_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    let dash_socket = "[local]\ntmux_socket = \"-bad\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(dash_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    for traversal in [".", "..", "a\\\\b"] {
        let bad = format!("[local]\ntmux_socket = \"{traversal}\"\n");
        assert!(matches!(
            CodeBuddyConfig::parse_toml(&bad),
            Err(HostConfigError::InvalidField {
                field: "tmux_socket",
                ..
            })
        ));
    }

    for bad_session in ["bad session", "work:one", "work.one"] {
        let bad = format!("[local]\ntmux_session = \"{bad_session}\"\n");
        assert!(matches!(
            CodeBuddyConfig::parse_toml(&bad),
            Err(HostConfigError::InvalidField {
                field: "tmux_session",
                ..
            })
        ));
    }

    let bad_bool = "[local]\npersistent_tmux = \"yes\"\n";
    assert!(matches!(
        CodeBuddyConfig::parse_toml(bad_bool),
        Err(HostConfigError::Parse { .. })
    ));
    Ok(())
}

static NEXT_TEMP_CONFIG_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempConfigDir {
    path: PathBuf,
}

impl TempConfigDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let seq = NEXT_TEMP_CONFIG_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "code-buddy-host-config-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempConfigDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn add_and_remove_remote_host_preserves_other_config_sections_and_validates_strictly()
-> Result<(), Box<dyn std::error::Error>> {
    let original = r#"# User Code Buddy config
[local]
id = "local"
label = "MacBook Pro"

[tickets]
watched_repos = ["OwO-Workshop/owo-mux"]

[dispatch]
default_host = "devbox"
default_agent = "agy"

[repos]
"OwO-Workshop/owo-mux" = "/workspace/code-buddy"

[mcp]
allow_orchestrate = false

[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"
default_working_directory = "/workspace"
"#;

    let mut studio = RemoteHostConfig::new(HostId::new("studio.1"), "Mac Studio", "studio-ssh")?;
    studio.tmux_session = "dev-work".to_string();
    studio.default_working_directory = Some("/home/user/src".to_string());

    let added = add_remote_host_to_toml(original, &studio)?;
    assert!(added.contains("[hosts.\"studio.1\"]"));
    assert!(added.contains("[tickets]"));
    assert!(added.contains("[dispatch]"));
    assert!(added.contains("[repos]"));
    assert!(added.contains("[mcp]"));
    assert!(added.contains("[hosts.devbox]"));

    let parsed_added = CodeBuddyConfig::parse_toml(&added)?;
    assert_eq!(parsed_added.hosts.len(), 2);
    assert_eq!(parsed_added.hosts[0].id, HostId::new("devbox"));
    assert_eq!(parsed_added.hosts[1].id, HostId::new("studio.1"));
    assert_eq!(parsed_added.hosts[1].label, "Mac Studio");
    assert_eq!(parsed_added.hosts[1].ssh_alias, "studio-ssh");
    assert_eq!(parsed_added.hosts[1].tmux_session, "dev-work");
    assert_eq!(
        parsed_added.hosts[1].default_working_directory.as_deref(),
        Some("/home/user/src")
    );
    assert_eq!(
        parse_tickets_config(&added)?,
        parse_tickets_config(original)?
    );
    assert_eq!(parse_mcp_config(&added)?, parse_mcp_config(original)?);

    assert_eq!(
        add_remote_host_to_toml(&added, &studio),
        Err(HostConfigError::DuplicateHostId("studio.1".into()))
    );

    let local_collision =
        RemoteHostConfig::new(HostId::new("local"), "Duplicate Local", "local-ssh")?;
    assert!(matches!(
        add_remote_host_to_toml(original, &local_collision),
        Err(HostConfigError::InvalidField { field: "id", .. })
    ));

    let (after_remove, removed) = remove_remote_host_from_toml(&added, &HostId::new("devbox"))?;
    assert!(removed);
    let parsed_after = CodeBuddyConfig::parse_toml(&after_remove)?;
    assert_eq!(parsed_after.hosts.len(), 1);
    assert_eq!(parsed_after.hosts[0].id, HostId::new("studio.1"));
    assert_eq!(
        parse_tickets_config(&after_remove)?,
        parse_tickets_config(original)?
    );
    assert_eq!(
        parse_mcp_config(&after_remove)?,
        parse_mcp_config(original)?
    );

    let (unchanged, removed_again) =
        remove_remote_host_from_toml(&after_remove, &HostId::new("devbox"))?;
    assert!(!removed_again);
    assert_eq!(unchanged, after_remove);

    let array_toml = r#"[tickets]
watched_repos = ["OwO-Workshop/owo-mux"]

[[hosts]]
id = "alpha"
ssh_alias = "alpha-box"

[[hosts]]
id = "beta"
ssh_alias = "beta-box"
"#;
    let (after_array_remove, array_removed) =
        remove_remote_host_from_toml(array_toml, &HostId::new("alpha"))?;
    assert!(array_removed);
    let parsed_array = CodeBuddyConfig::parse_toml(&after_array_remove)?;
    assert_eq!(parsed_array.hosts.len(), 1);
    assert_eq!(parsed_array.hosts[0].id, HostId::new("beta"));

    let with_following_header_comment = r#"[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"

# Tickets configuration header
[tickets]
watched_repos = ["OwO-Workshop/owo-mux"]
"#;
    let (after_comment_preserve, preserved_removed) =
        remove_remote_host_from_toml(with_following_header_comment, &HostId::new("devbox"))?;
    assert!(preserved_removed);
    assert!(after_comment_preserve.contains("# Tickets configuration header"));
    assert!(after_comment_preserve.contains("[tickets]"));

    let mut bad_cwd_host = RemoteHostConfig::new(HostId::new("badcwd"), "Bad CWD", "badcwd")?;
    bad_cwd_host.default_working_directory = Some("/tmp/bad\x1bpath".into());
    assert!(matches!(
        bad_cwd_host.validate(),
        Err(HostConfigError::InvalidField {
            field: "default_working_directory",
            ..
        })
    ));

    assert!(matches!(
        add_remote_host_to_toml("not valid toml = 1\n", &studio),
        Err(HostConfigError::Parse { .. })
    ));

    let dir = TempConfigDir::new("atomic")?;
    let cfg_path = dir.path.join("code-buddy/config.toml");
    assert!(!remove_remote_host_from_config_path(
        &cfg_path,
        &HostId::new("devbox")
    )?);

    let devbox = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    add_remote_host_to_config_path(&cfg_path, &devbox)?;
    #[cfg(unix)]
    {
        let mode = fs::metadata(&cfg_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let loaded = CodeBuddyConfig::load_from_path(&cfg_path)?;
    assert_eq!(loaded.hosts.len(), 1);
    assert_eq!(loaded.hosts[0].id, HostId::new("devbox"));

    assert!(remove_remote_host_from_config_path(
        &cfg_path,
        &HostId::new("devbox")
    )?);
    let loaded_empty = CodeBuddyConfig::load_from_path(&cfg_path)?;
    assert!(loaded_empty.hosts.is_empty());

    Ok(())
}
