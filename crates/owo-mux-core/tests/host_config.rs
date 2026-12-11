use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    DEFAULT_CONTROL_PERSIST_SECS, DEFAULT_LOCAL_HOST_ID, DEFAULT_LOCAL_HOST_LABEL,
    DEFAULT_LOCAL_TMUX_SESSION, DEFAULT_LOCAL_TMUX_SOCKET, DEFAULT_PAUSE_AFTER_SECS,
    DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS, DEFAULT_TMUX_SESSION_NAME, HostConfigError, HostId, HostKind,
    LocalHostConfig, MAX_CONTROL_PATH_BYTES, MAX_OWO_SHARED_CONFIG_BYTES, McpConfig, OwoMuxConfig,
    RemoteHostConfig, ThemePreset, TicketsConfig, add_remote_host_to_config_path,
    add_remote_host_to_toml, build_remote_tmux_command, build_ssh_control_args,
    build_ssh_multiplexed_command_args, command_control_socket_path_checked,
    default_control_socket_path, default_control_socket_path_checked,
    default_owo_shared_config_path, load_shared_theme_preset_from_path,
    load_theme_preset_from_config_dir, parse_mcp_config, parse_shared_theme_preset_toml,
    parse_tickets_config, prepare_ssh_control_socket_dir, read_default_config_file,
    remove_remote_host_from_config_path, remove_remote_host_from_toml, resolve_control_socket_path,
    resolve_owo_config_dir_from_env, resolve_owo_shared_config_path_from_env,
};

#[test]
fn parses_named_host_table_with_sensible_defaults_and_ignores_sibling_sections()
-> Result<(), HostConfigError> {
    let toml = r#"
        [tickets]
        repository = "owo-workshop/owo-mux"

        # Primary Dev Box build workstation
        [hosts.devbox]
        label = "Dev Box"
        ssh_alias = "devbox"
        local_forwards = ["1455:localhost:1455",]
        default_working_directory = "/workspace"
        drop_staging_dir = "/workspace/.tmp/custom-drops"
    "#;

    let cfg = OwoMuxConfig::parse_toml(toml)?;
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
        tmux_socket = "owo-mux"
        tmux_session = "work"
        adopt_existing_sessions = false
        compression = true
        control_persist_secs = 900
        server_alive_interval_secs = 20
        server_alive_count_max = 4
        pause_after_secs = 10
    "#;

    let cfg = OwoMuxConfig::parse_toml(toml)?;
    assert_eq!(cfg.hosts.len(), 1);
    let devbox = &cfg.hosts[0];
    assert_eq!(devbox.label, "devbox");
    assert_eq!(devbox.tmux_socket.as_deref(), Some("owo-mux"));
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
        OwoMuxConfig::parse_toml(missing_alias),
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
        OwoMuxConfig::parse_toml(duplicate_ids),
        Err(HostConfigError::DuplicateHostId("devbox".into()))
    );

    let unknown_field = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        typo_key = true
    "#;
    assert_eq!(
        OwoMuxConfig::parse_toml(unknown_field),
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
        OwoMuxConfig::parse_toml(duplicate_key),
        Err(HostConfigError::Parse { .. })
    ));

    let id_override = r#"
        [hosts.devbox]
        id = "other"
        ssh_alias = "devbox"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(id_override),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_quotes = r#"
        [hosts.devbox]
        label = "Dev" "Box"
        ssh_alias = "devbox"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(bad_quotes),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_array = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        local_forwards = ["1455:localhost:1455", , "8080:localhost:8080"]
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(bad_array),
        Err(HostConfigError::Parse { .. })
    ));

    let zero_keepalive = r#"
        [hosts.devbox]
        ssh_alias = "devbox"
        server_alive_interval_secs = 0
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(zero_keepalive),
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
        OwoMuxConfig::parse_toml(relative_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));

    let control_char_staging_dir =
        "[hosts.devbox]\nssh_alias = \"devbox\"\ndrop_staging_dir = \"/tmp/bad\\ndrop\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(control_char_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));

    let tab_staging_dir =
        "[hosts.devbox]\nssh_alias = \"devbox\"\ndrop_staging_dir = \"/tmp/bad\\tdrop\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(tab_staging_dir),
        Err(HostConfigError::InvalidField {
            field: "drop_staging_dir",
            ..
        })
    ));
}

#[test]
fn missing_config_file_returns_empty_config_not_error() -> Result<(), HostConfigError> {
    let nonexistent = Path::new("/tmp/owo-mux-nonexistent-config-file-14.toml");
    let cfg = OwoMuxConfig::load_from_path(nonexistent)?;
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
        remote_cmd.contains(
            "if tmux has-session 2>/dev/null; then exec tmux -u -C attach-session; else exec tmux -u -C new-session -s 'owo-mux'; fi"
        )
    );

    let mut isolated = host.clone();
    isolated.tmux_socket = Some("owo-mux".into());
    let isolated_cmd = build_remote_tmux_command(&isolated)?;
    assert!(isolated_cmd.contains("exec tmux -L 'owo-mux' -u -C new-session -A -s 'owo-mux'"));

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

    let cfg = OwoMuxConfig::parse_toml(shared_toml)?;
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

    let omitted = OwoMuxConfig::parse_toml(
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

    let id_only = OwoMuxConfig::parse_toml("[local]\nid = \"studio\"\n")?;
    assert_eq!(
        id_only.local,
        Some(LocalHostConfig::new(HostId::new("studio"), "studio")?)
    );

    let label_only = OwoMuxConfig::parse_toml("[local]\nlabel = \"Work Laptop\"\n")?;
    assert_eq!(
        label_only.local,
        Some(LocalHostConfig::new(
            HostId::new(DEFAULT_LOCAL_HOST_ID),
            "Work Laptop"
        )?)
    );

    let empty_local = OwoMuxConfig::parse_toml("[local]\n")?;
    assert_eq!(empty_local.local, Some(LocalHostConfig::default()));

    let quoted_local = OwoMuxConfig::parse_toml("[\"local\"]\nid = \"devbox\"\n")?;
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
        OwoMuxConfig::parse_toml(duplicate_section),
        Err(HostConfigError::Parse { .. })
    ));

    let array_local = r#"
        [[local]]
        id = "devbox"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(array_local),
        Err(HostConfigError::Parse { .. })
    ));

    let unknown_key = r#"
        [local]
        id = "devbox"
        ssh_alias = "devbox"
    "#;
    assert_eq!(
        OwoMuxConfig::parse_toml(unknown_key),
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
        OwoMuxConfig::parse_toml(duplicate_key),
        Err(HostConfigError::Parse { .. })
    ));

    let bad_id = r#"
        [local]
        id = "bad host"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(bad_id),
        Err(HostConfigError::InvalidField { field: "id", .. })
    ));

    let empty_label = r#"
        [local]
        id = "devbox"
        label = "   "
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(empty_label),
        Err(HostConfigError::InvalidField { field: "label", .. })
    ));

    let leading_dash_id = r#"
        [local]
        id = "-devbox"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(leading_dash_id),
        Err(HostConfigError::InvalidField { field: "id", .. })
    ));

    let control_char_label = "[local]\nid = \"devbox\"\nlabel = \"Dev\\nBox\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(control_char_label),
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

    let configured = OwoMuxConfig::parse_toml(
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
        OwoMuxConfig::parse_toml(empty_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    let slash_socket = "[local]\ntmux_socket = \"bad/socket\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(slash_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    let dash_socket = "[local]\ntmux_socket = \"-bad\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(dash_socket),
        Err(HostConfigError::InvalidField {
            field: "tmux_socket",
            ..
        })
    ));

    for traversal in [".", "..", "a\\\\b"] {
        let bad = format!("[local]\ntmux_socket = \"{traversal}\"\n");
        assert!(matches!(
            OwoMuxConfig::parse_toml(&bad),
            Err(HostConfigError::InvalidField {
                field: "tmux_socket",
                ..
            })
        ));
    }

    for bad_session in ["bad session", "work:one", "work.one"] {
        let bad = format!("[local]\ntmux_session = \"{bad_session}\"\n");
        assert!(matches!(
            OwoMuxConfig::parse_toml(&bad),
            Err(HostConfigError::InvalidField {
                field: "tmux_session",
                ..
            })
        ));
    }

    let bad_bool = "[local]\npersistent_tmux = \"yes\"\n";
    assert!(matches!(
        OwoMuxConfig::parse_toml(bad_bool),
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
            "owo-mux-host-config-{label}-{}-{seq}",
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
    let original = r#"# User OwO Mux config
[local]
id = "local"
label = "MacBook Pro"

[tickets]
watched_repos = ["owo-workshop/owo-mux"]

[dispatch]
default_host = "devbox"
default_agent = "agy"

[repos]
"owo-workshop/owo-mux" = "/workspace/owo-mux"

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

    let parsed_added = OwoMuxConfig::parse_toml(&added)?;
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
    let parsed_after = OwoMuxConfig::parse_toml(&after_remove)?;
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
watched_repos = ["owo-workshop/owo-mux"]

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
    let parsed_array = OwoMuxConfig::parse_toml(&after_array_remove)?;
    assert_eq!(parsed_array.hosts.len(), 1);
    assert_eq!(parsed_array.hosts[0].id, HostId::new("beta"));

    let with_following_header_comment = r#"[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"

# Tickets configuration header
[tickets]
watched_repos = ["owo-workshop/owo-mux"]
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
    let cfg_path = dir.path.join("owo/mux.toml");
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
        if let Some(parent) = cfg_path.parent() {
            let dir_mode = fs::metadata(parent)?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
    }
    let loaded = OwoMuxConfig::load_from_path(&cfg_path)?;
    assert_eq!(loaded.hosts.len(), 1);
    assert_eq!(loaded.hosts[0].id, HostId::new("devbox"));

    assert!(remove_remote_host_from_config_path(
        &cfg_path,
        &HostId::new("devbox")
    )?);
    let loaded_empty = OwoMuxConfig::load_from_path(&cfg_path)?;
    assert!(loaded_empty.hosts.is_empty());

    Ok(())
}

#[test]
fn config_loader_reads_canonical_owo_mux_toml_only() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempConfigDir::new("canonical")?;
    let primary = dir.path.join("owo/mux.toml");

    let empty_cfg = OwoMuxConfig::load_from_path(&primary)?;
    assert!(empty_cfg.hosts.is_empty());
    assert!(
        read_default_config_file(&primary)
            .map_err(|(p, err)| format!("{}: {err}", p.display()))?
            .is_none()
    );
    assert_eq!(McpConfig::load_from_path(&primary)?.allow_orchestrate, None);

    fs::create_dir_all(dir.path.join("owo"))?;
    fs::write(
        &primary,
        "[hosts.newbox]\nssh_alias = \"newbox\"\n\n[mcp]\nallow_orchestrate = true\n",
    )?;
    let primary_cfg = OwoMuxConfig::load_from_path(&primary)?;
    assert_eq!(primary_cfg.hosts.len(), 1);
    assert_eq!(primary_cfg.hosts[0].id, HostId::new("newbox"));
    assert_eq!(
        McpConfig::load_from_path(&primary)?.allow_orchestrate,
        Some(true)
    );

    if let Some(default_path) = OwoMuxConfig::default_path() {
        assert!(default_path.ends_with("mux.toml"));
    }
    assert_eq!(OwoMuxConfig::legacy_default_path(), None);
    Ok(())
}

#[test]
fn host_mutations_preserve_existing_sections_in_canonical_config()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempConfigDir::new("canonical-mutate")?;
    let primary = dir.path.join("owo/mux.toml");
    if let Some(primary_parent) = primary.parent() {
        fs::create_dir_all(primary_parent)?;
    }
    fs::write(
        &primary,
        "[local]\nid = \"laptop\"\n\n[hosts.alpha]\nssh_alias = \"alpha-box\"\n\n[mcp]\nallow_orchestrate = true\n\n[tickets]\nwatched_repos = [\"owo-workshop/owo-mux\"]\n",
    )?;

    let beta = RemoteHostConfig::new(HostId::new("beta"), "Beta", "beta-box")?;
    add_remote_host_to_config_path(&primary, &beta)?;

    let updated = OwoMuxConfig::load_from_path(&primary)?;
    assert_eq!(updated.resolved_local_host().id, HostId::new("laptop"));
    assert_eq!(updated.hosts.len(), 2);
    assert_eq!(updated.hosts[0].id, HostId::new("alpha"));
    assert_eq!(updated.hosts[1].id, HostId::new("beta"));
    assert_eq!(
        McpConfig::load_from_path(&primary)?.allow_orchestrate,
        Some(true)
    );
    assert_eq!(
        parse_tickets_config(&fs::read_to_string(&primary)?)?
            .watched_repos
            .len(),
        1
    );

    assert!(remove_remote_host_from_config_path(
        &primary,
        &HostId::new("alpha"),
    )?);
    let after_remove = OwoMuxConfig::load_from_path(&primary)?;
    assert_eq!(after_remove.hosts.len(), 1);
    assert_eq!(after_remove.hosts[0].id, HostId::new("beta"));
    Ok(())
}

#[test]
fn one_off_commands_use_their_own_ssh_master_apart_from_the_tmux_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let mut host = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox.internal")?;
    host.local_forwards = vec!["3000:localhost:3000".into()];

    let stream_sock = default_control_socket_path_checked(&host)?;
    let command_sock = command_control_socket_path_checked(&host)?;
    assert_ne!(stream_sock, command_sock);
    assert_eq!(stream_sock.parent(), command_sock.parent());
    assert_eq!(
        stream_sock.as_os_str().len(),
        command_sock.as_os_str().len()
    );
    assert!(
        command_sock
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("c-"))
    );

    let args = build_ssh_multiplexed_command_args("devbox.internal", Some(&host), "true");
    let command_path = command_sock.to_string_lossy();
    assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", &format!("ControlPath={command_path}")])
    );
    assert!(args.windows(2).any(|w| w == ["-o", "ControlPersist=600"]));
    assert!(!args.contains(&"-L".to_string()));
    assert!(
        !args
            .iter()
            .any(|arg| arg == &format!("ControlPath={}", stream_sock.to_string_lossy()))
    );

    host.control_persist_secs = 0;
    let direct = build_ssh_multiplexed_command_args("devbox.internal", Some(&host), "true");
    assert!(!direct.iter().any(|arg| arg.starts_with("Control")));
    Ok(())
}

#[test]
fn ssh_control_socket_path_uses_per_user_temp_dir_never_tmp_and_stays_within_86_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let host = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox.internal")?;

    let default_sock = default_control_socket_path_checked(&host)?;
    assert_eq!(default_sock, default_control_socket_path(&host));
    let default_str = default_sock.to_string_lossy();
    assert!(
        !default_str.starts_with("/tmp/")
            && !default_str.starts_with("/private/tmp/")
            && !default_str.starts_with("/var/tmp/")
            && !default_str.starts_with("/private/var/tmp/"),
        "SSH ControlPath must never live under shared /tmp or /var/tmp: {default_str}"
    );
    assert!(default_sock.is_absolute());
    assert!(default_str.ends_with(".sock"));
    assert!(
        default_str.len() <= MAX_CONTROL_PATH_BYTES,
        "default control socket path ({} B) exceeded {MAX_CONTROL_PATH_BYTES} B: {default_str}",
        default_str.len()
    );

    let darwin_temp = Path::new("/var/folders/ab/0123456789abcdefghij0123456789/T/");
    let home = Path::new("/home/demo");
    let from_darwin = resolve_control_socket_path(&host, Some(darwin_temp), Some(home))?;
    let from_darwin_str = from_darwin.to_string_lossy();
    assert!(
        from_darwin_str.starts_with("/var/folders/ab/0123456789abcdefghij0123456789/T/owo-ssh/s-"),
        "unexpected darwin temp socket path: {from_darwin_str}"
    );
    assert!(from_darwin_str.len() <= MAX_CONTROL_PATH_BYTES);

    let from_home_fallback = resolve_control_socket_path(&host, None, Some(home))?;
    let from_home_str = from_home_fallback.to_string_lossy();
    assert!(
        from_home_str.starts_with("/home/demo/Library/Caches/owo-mux/ssh/s-"),
        "unexpected home fallback socket path: {from_home_str}"
    );
    assert!(from_home_str.len() <= MAX_CONTROL_PATH_BYTES);

    let long_user_home = Path::new("/home/abcdefghijklmnopqrstuvwxyz012345");
    let long_home_sock = resolve_control_socket_path(&host, None, Some(long_user_home))?;
    let long_home_str = long_home_sock.to_string_lossy();
    assert!(
        long_home_str
            .starts_with("/home/abcdefghijklmnopqrstuvwxyz012345/Library/Caches/owo-mux/ssh/s-"),
        "unexpected long-username fallback path: {long_home_str}"
    );
    assert!(
        long_home_str.len() <= MAX_CONTROL_PATH_BYTES,
        "long-user control socket path ({} B) exceeded {MAX_CONTROL_PATH_BYTES} B: {long_home_str}",
        long_home_str.len()
    );

    for forbidden in [
        "/tmp",
        "/tmp/sub",
        "/private/tmp",
        "/var/tmp",
        "/private/var/tmp",
        "/var/../tmp",
        "relative/dir",
        "/home/demo/%C",
    ] {
        assert!(
            resolve_control_socket_path(&host, Some(Path::new(forbidden)), None).is_err(),
            "resolve_control_socket_path must reject {forbidden:?}"
        );
    }
    assert!(resolve_control_socket_path(&host, None, None).is_err());

    let short_root = std::env::temp_dir().join(format!("om222-{}", std::process::id()));
    let _ = fs::remove_dir_all(&short_root);
    fs::create_dir_all(&short_root)?;
    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = DirCleanup(short_root.clone());

    let real_sock = short_root.join("d").join("s-12345678.sock");
    prepare_ssh_control_socket_dir(&real_sock)?;
    #[cfg(unix)]
    {
        let parent = real_sock
            .parent()
            .ok_or("expected parent dir for real_sock")?;
        let mode = fs::symlink_metadata(parent)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let tightenable_dir = short_root.join("r");
        fs::create_dir_all(&tightenable_dir)?;
        fs::set_permissions(&tightenable_dir, fs::Permissions::from_mode(0o750))?;
        let tightenable_sock = tightenable_dir.join("s-12345678.sock");
        prepare_ssh_control_socket_dir(&tightenable_sock)?;
        assert_eq!(
            fs::symlink_metadata(&tightenable_dir)?.permissions().mode() & 0o777,
            0o700
        );

        let writable_dir = short_root.join("w");
        fs::create_dir_all(&writable_dir)?;
        fs::set_permissions(&writable_dir, fs::Permissions::from_mode(0o775))?;
        let writable_sock = writable_dir.join("s-12345678.sock");
        assert!(
            prepare_ssh_control_socket_dir(&writable_sock).is_err(),
            "group/world-writable dir (mode & 0o022 != 0) must be rejected fail-closed"
        );

        let target_dir = short_root.join("t");
        fs::create_dir_all(&target_dir)?;
        let symlink_dir = short_root.join("l");
        symlink(&target_dir, &symlink_dir)?;
        let symlinked_sock = symlink_dir.join("s-12345678.sock");
        assert!(
            prepare_ssh_control_socket_dir(&symlinked_sock).is_err(),
            "symlink parent dir must be rejected fail-closed"
        );

        let regular_file_sock = short_root.join("d").join("regular.sock");
        fs::write(&regular_file_sock, b"squatter")?;
        assert!(
            prepare_ssh_control_socket_dir(&regular_file_sock).is_err(),
            "pre-existing regular file at socket_path must be rejected fail-closed"
        );

        let symlink_file_sock = short_root.join("d").join("sym.sock");
        symlink(&regular_file_sock, &symlink_file_sock)?;
        assert!(
            prepare_ssh_control_socket_dir(&symlink_file_sock).is_err(),
            "pre-existing symlink at socket_path must be rejected fail-closed"
        );
    }

    assert!(prepare_ssh_control_socket_dir(Path::new("/tmp/s-1.sock")).is_err());
    assert!(prepare_ssh_control_socket_dir(Path::new("relative/s-1.sock")).is_err());
    assert!(prepare_ssh_control_socket_dir(&short_root.join("d/%C.sock")).is_err());
    let overlong_sock = short_root.join(format!("{}.sock", "x".repeat(MAX_CONTROL_PATH_BYTES)));
    assert!(
        prepare_ssh_control_socket_dir(&overlong_sock).is_err(),
        "overlong socket path must be rejected fail-closed"
    );

    Ok(())
}

#[test]
fn unified_config_dir_resolution_honors_owo_config_dir_xdg_and_home() {
    assert_eq!(
        resolve_owo_config_dir_from_env(
            Some("/custom/owo-dir"),
            Some("/custom/xdg"),
            Some("/home/demo"),
        ),
        Some(PathBuf::from("/custom/owo-dir"))
    );

    assert_eq!(
        resolve_owo_config_dir_from_env(None, Some("/custom/xdg"), Some("/home/demo")),
        Some(PathBuf::from("/custom/xdg/owo"))
    );
    assert_eq!(
        resolve_owo_config_dir_from_env(Some("   "), Some("/custom/xdg"), Some("/home/demo")),
        Some(PathBuf::from("/custom/xdg/owo"))
    );
    assert_eq!(
        resolve_owo_config_dir_from_env(
            Some("relative/owo"),
            Some("/custom/xdg"),
            Some("/home/demo"),
        ),
        Some(PathBuf::from("/custom/xdg/owo"))
    );
    assert_eq!(
        resolve_owo_config_dir_from_env(
            Some("/custom/../escape"),
            Some("relative/xdg"),
            Some("/home/demo"),
        ),
        Some(PathBuf::from("/home/demo/.config/owo"))
    );

    assert_eq!(
        resolve_owo_config_dir_from_env(None, None, Some("/home/demo")),
        Some(PathBuf::from("/home/demo/.config/owo"))
    );

    assert_eq!(resolve_owo_config_dir_from_env(None, None, None), None);

    assert_eq!(OwoMuxConfig::default_path(), TicketsConfig::default_path());
    assert_eq!(
        OwoMuxConfig::default_path(),
        McpConfig::default_config_path()
    );
    assert_eq!(OwoMuxConfig::legacy_default_path(), None);
}

#[test]
fn resolves_shared_owo_toml_path_honoring_env_precedence_and_rejecting_unsafe_values() {
    assert_eq!(
        resolve_owo_shared_config_path_from_env(
            Some("/custom/owo-dir"),
            Some("/custom/xdg"),
            Some("/home/demo"),
        ),
        Some(PathBuf::from("/custom/owo-dir/owo.toml"))
    );
    assert_eq!(
        resolve_owo_shared_config_path_from_env(None, Some("/custom/xdg"), Some("/home/demo")),
        Some(PathBuf::from("/custom/xdg/owo/owo.toml"))
    );
    assert_eq!(
        resolve_owo_shared_config_path_from_env(None, None, Some("/home/demo")),
        Some(PathBuf::from("/home/demo/.config/owo/owo.toml"))
    );
    assert_eq!(
        resolve_owo_shared_config_path_from_env(
            Some("/custom/../escape"),
            Some("relative/xdg"),
            Some("/home/demo"),
        ),
        Some(PathBuf::from("/home/demo/.config/owo/owo.toml"))
    );
    assert_eq!(
        resolve_owo_shared_config_path_from_env(None, None, None),
        None
    );
    if let Some(path) = default_owo_shared_config_path() {
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("owo.toml")
        );
    }
}

#[test]
fn parses_shared_owo_toml_theme_preset_for_all_presets_and_rejects_invalid()
-> Result<(), HostConfigError> {
    assert_eq!(
        parse_shared_theme_preset_toml(
            "schema_version = 1\n[hotkeys]\nopen_control = \"Cmd+Comma\"\n"
        )?,
        None
    );

    for preset in ThemePreset::ALL {
        let doc = format!(
            "schema_version = 1\nactive_profile = \"default\"\n\n[theme]\npreset = \"{}\" # inline comment\nfollow_system = false\naccent_hex = \"#C8A86B\"\n\n[agents.claude]\nbinary = \"claude\"\n",
            preset.spec_id()
        );
        assert_eq!(parse_shared_theme_preset_toml(&doc)?, Some(preset));
    }

    assert_eq!(
        parse_shared_theme_preset_toml("schema_version = 1\ntheme.preset = 'tokyo-night'\n")?,
        Some(ThemePreset::TokyoNight)
    );

    let multiline_spoof =
        "[profiles.focus]\ndescription = \"\"\"\n[theme]\npreset = \"nord\"\n\"\"\"\n";
    assert_eq!(parse_shared_theme_preset_toml(multiline_spoof)?, None);

    let mux_with_theme =
        "[theme]\npreset = \"nord\"\n\n[local]\nid = \"local\"\nlabel = \"Local\"\n";
    let parsed_mux = OwoMuxConfig::parse_toml(mux_with_theme)?;
    assert_eq!(parsed_mux.resolved_local_host().id, HostId::new("local"));
    assert_eq!(
        parse_shared_theme_preset_toml(mux_with_theme)?,
        Some(ThemePreset::Nord)
    );

    assert!(matches!(
        parse_shared_theme_preset_toml("[theme]\npreset = \"not_a_real_preset\"\n"),
        Err(HostConfigError::InvalidField {
            field: "preset",
            ..
        })
    ));
    assert!(matches!(
        parse_shared_theme_preset_toml("[theme]\npreset = \"nord\"\npreset = \"gruvbox\"\n"),
        Err(HostConfigError::Parse { .. })
    ));
    assert!(matches!(
        parse_shared_theme_preset_toml("[theme]\npreset = 42\n"),
        Err(HostConfigError::Parse { .. })
    ));
    assert!(matches!(
        parse_shared_theme_preset_toml("[theme] trailing_garbage\npreset = \"nord\"\n"),
        Err(HostConfigError::Parse { .. })
    ));
    Ok(())
}

#[test]
fn loads_shared_owo_toml_with_non_symlink_bounded_reads_and_mux_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let unique = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root_guard = TempDirGuard(std::env::temp_dir().join(format!(
        "owo-mux-shared-theme-test-{}-{unique}",
        std::process::id()
    )));
    let root = &root_guard.0;
    fs::create_dir_all(root)?;

    let owo_path = root.join("owo.toml");
    let mux_path = root.join("mux.toml");

    assert_eq!(load_shared_theme_preset_from_path(&owo_path)?, None);
    assert_eq!(load_theme_preset_from_config_dir(root), (None, None));
    assert!(matches!(
        load_theme_preset_from_config_dir(Path::new("")),
        (None, Some(HostConfigError::Io { .. }))
    ));

    fs::write(&mux_path, "[theme]\npreset = \"slate_light\"\n")?;
    assert_eq!(
        load_theme_preset_from_config_dir(root),
        (Some(ThemePreset::SlateLight), None)
    );

    fs::write(
        &owo_path,
        "schema_version = 1\n[theme]\npreset = \"tokyo_night\"\n",
    )?;
    assert_eq!(
        load_shared_theme_preset_from_path(&owo_path)?,
        Some(ThemePreset::TokyoNight)
    );
    assert_eq!(
        load_theme_preset_from_config_dir(root),
        (Some(ThemePreset::TokyoNight), None)
    );

    let oversized = format!(
        "[theme]\npreset = \"nord\"\n# {}\n",
        "x".repeat(MAX_OWO_SHARED_CONFIG_BYTES + 64)
    );
    fs::write(&owo_path, oversized)?;
    assert!(matches!(
        load_shared_theme_preset_from_path(&owo_path),
        Err(HostConfigError::Io { .. })
    ));
    let (fallback_preset, fallback_err) = load_theme_preset_from_config_dir(root);
    assert_eq!(fallback_preset, Some(ThemePreset::SlateLight));
    assert!(matches!(fallback_err, Some(HostConfigError::Io { .. })));

    assert!(matches!(
        load_shared_theme_preset_from_path(root),
        Err(HostConfigError::Io { .. })
    ));

    #[cfg(unix)]
    {
        let target = root.join("real.toml");
        fs::write(&target, "[theme]\npreset = \"midnight\"\n")?;
        let link_path = root.join("link-owo.toml");
        symlink(&target, &link_path)?;
        assert!(matches!(
            load_shared_theme_preset_from_path(&link_path),
            Err(HostConfigError::Io { .. })
        ));

        let linked_dir = root.join("linked-config-dir");
        symlink(root, &linked_dir)?;
        assert!(matches!(
            load_theme_preset_from_config_dir(&linked_dir),
            (None, Some(HostConfigError::Io { .. }))
        ));
    }

    Ok(())
}

#[test]
fn mux_toml_parse_accepts_schema_version_1_and_rejects_invalid_or_duplicate()
-> Result<(), Box<dyn std::error::Error>> {
    let minimal = OwoMuxConfig::parse_toml("schema_version = 1\n")?;
    assert!(minimal.hosts.is_empty());

    let with_host = OwoMuxConfig::parse_toml(
        "schema_version = 1 # canonical schema\n\n[hosts.devbox]\nssh_alias = \"devbox\"\n",
    )?;
    assert_eq!(with_host.hosts.len(), 1);
    assert_eq!(with_host.hosts[0].id, HostId::new("devbox"));

    for bad in [
        "schema_version = 2\n",
        "schema_version = 0\n",
        "schema_version = \"1\"\n",
        "schema_version = 1\nschema_version = 1\n",
    ] {
        assert!(
            matches!(
                OwoMuxConfig::parse_toml(bad),
                Err(HostConfigError::Parse { .. })
            ),
            "expected parse error for `{bad}`"
        );
    }

    Ok(())
}

#[test]
fn mux_toml_writes_always_include_schema_version_1_without_duplicating_and_round_trip()
-> Result<(), Box<dyn std::error::Error>> {
    let devbox = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    let studio = RemoteHostConfig::new(HostId::new("studio"), "Mac Studio", "studio-ssh")?;

    let from_empty = add_remote_host_to_toml("", &devbox)?;
    assert!(from_empty.starts_with("schema_version = 1\n"));
    assert_eq!(from_empty.matches("schema_version").count(), 1);
    let parsed_empty = OwoMuxConfig::parse_toml(&from_empty)?;
    assert_eq!(parsed_empty.hosts.len(), 1);
    assert_eq!(parsed_empty.hosts[0].id, HostId::new("devbox"));

    let legacy_without_schema = r#"# User OwO Mux config
[local]
id = "local"
label = "Mac Mini"

[theme]
preset = "nord"

[tickets]
watched_repos = ["owo-workshop/owo-mux"]

[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"
"#;
    let upgraded = add_remote_host_to_toml(legacy_without_schema, &studio)?;
    assert!(upgraded.starts_with("schema_version = 1\n"));
    assert_eq!(upgraded.matches("schema_version").count(), 1);
    assert!(upgraded.contains("# User OwO Mux config"));
    assert_eq!(
        parse_shared_theme_preset_toml(&upgraded)?,
        Some(ThemePreset::Nord)
    );
    assert_eq!(
        parse_tickets_config(&upgraded)?,
        parse_tickets_config(legacy_without_schema)?
    );

    let third = RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini-ssh")?;
    let already_versioned = add_remote_host_to_toml(&upgraded, &third)?;
    assert_eq!(already_versioned.matches("schema_version").count(), 1);
    let parsed_three = OwoMuxConfig::parse_toml(&already_versioned)?;
    assert_eq!(parsed_three.hosts.len(), 3);

    let (after_remove_last, removed_last) =
        remove_remote_host_from_toml(&from_empty, &HostId::new("devbox"))?;
    assert!(removed_last);
    assert_eq!(after_remove_last, "schema_version = 1\n");
    assert!(
        OwoMuxConfig::parse_toml(&after_remove_last)?
            .hosts
            .is_empty()
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn mux_toml_enforces_0600_file_0700_dir_and_tightens_legacy_0644_on_load_and_save()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempConfigDir::new("schema-perms")?;
    let owo_dir = dir.path.join("owo");
    let cfg_path = owo_dir.join("mux.toml");

    fs::create_dir_all(&owo_dir)?;
    fs::set_permissions(&owo_dir, fs::Permissions::from_mode(0o755))?;
    fs::write(&cfg_path, "[hosts.devbox]\nssh_alias = \"devbox\"\n")?;
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644))?;

    let loaded = OwoMuxConfig::load_from_path(&cfg_path)?;
    assert_eq!(loaded.hosts.len(), 1);
    assert_eq!(
        fs::metadata(&cfg_path)?.permissions().mode() & 0o777,
        0o600,
        "loading legacy 0644 mux.toml owned by current UID must auto-tighten to 0600"
    );

    fs::set_permissions(&owo_dir, fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644))?;

    let studio = RemoteHostConfig::new(HostId::new("studio"), "Mac Studio", "studio-ssh")?;
    add_remote_host_to_config_path(&cfg_path, &studio)?;
    assert_eq!(fs::metadata(&cfg_path)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&owo_dir)?.permissions().mode() & 0o777, 0o700);
    let saved = fs::read_to_string(&cfg_path)?;
    assert!(saved.starts_with("schema_version = 1\n"));
    assert_eq!(saved.matches("schema_version").count(), 1);
    let round_tripped = OwoMuxConfig::load_from_path(&cfg_path)?;
    assert_eq!(round_tripped.hosts.len(), 2);

    fs::set_permissions(&owo_dir, fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644))?;
    assert!(remove_remote_host_from_config_path(
        &cfg_path,
        &HostId::new("studio")
    )?);
    assert_eq!(fs::metadata(&cfg_path)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&owo_dir)?.permissions().mode() & 0o777, 0o700);
    let after_remove = fs::read_to_string(&cfg_path)?;
    assert!(after_remove.starts_with("schema_version = 1\n"));
    assert_eq!(after_remove.matches("schema_version").count(), 1);
    assert_eq!(OwoMuxConfig::load_from_path(&cfg_path)?.hosts.len(), 1);

    Ok(())
}

#[test]
fn parse_shared_logging_config_toml_handles_tables_dotted_keys_and_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let parsed = owo_mux_core::parse_shared_logging_config_toml(
        r#"
schema_version = 1

[theme]
preset = "owo-brass"

[logging]
level = "warn"
max_file_mb = 25
max_rotated_files = 8

[logging.services]
owod = "info"
mux = "trace"
"#,
    )?;
    assert_eq!(parsed.level, owo_mux_core::LogLevel::Warn);
    assert_eq!(parsed.mux_level, Some(owo_mux_core::LogLevel::Trace));
    assert_eq!(parsed.effective_mux_level(), owo_mux_core::LogLevel::Trace);
    assert_eq!(parsed.max_file_mb, Some(25));
    assert_eq!(parsed.max_rotated_files, Some(8));

    let dotted = owo_mux_core::parse_shared_logging_config_toml(
        r#"
logging.level = "debug"
logging.services.mux = "error"
"#,
    )?;
    assert_eq!(dotted.level, owo_mux_core::LogLevel::Debug);
    assert_eq!(dotted.effective_mux_level(), owo_mux_core::LogLevel::Error);

    let fallback = owo_mux_core::parse_shared_logging_config_toml("[logging]\nlevel = \"warn\"\n")?;
    assert_eq!(fallback.effective_mux_level(), owo_mux_core::LogLevel::Warn);

    assert!(
        owo_mux_core::parse_shared_logging_config_toml("[logging]\nlevel = \"noisy\"\n").is_err()
    );
    assert!(
        owo_mux_core::parse_shared_logging_config_toml("[logging]\nmax_file_mb = 0\n").is_err()
    );
    assert!(
        owo_mux_core::parse_shared_logging_config_toml("[logging]\nmax_rotated_files = 99\n")
            .is_err()
    );

    let mut payload = serde_json::Map::new();
    payload.insert("level".into(), serde_json::Value::String("warn".into()));
    assert_eq!(
        owo_mux_core::resolve_logging_level_from_state_payload(&payload),
        Some(owo_mux_core::LogLevel::Warn)
    );
    let mut services = serde_json::Map::new();
    services.insert("mux".into(), serde_json::Value::String("debug".into()));
    payload.insert("services".into(), serde_json::Value::Object(services));
    assert_eq!(
        owo_mux_core::resolve_logging_level_from_state_payload(&payload),
        Some(owo_mux_core::LogLevel::Debug)
    );
    Ok(())
}

#[test]
fn shared_defaults_config_parses_validates_and_loads_from_owo_toml()
-> Result<(), Box<dyn std::error::Error>> {
    let parsed = owo_mux_core::parse_shared_defaults_config_toml(
        r#"
[theme]
preset = "owo_brass"

[defaults]
default_coding_agent = "claude"
default_model = "claude-sonnet-4-6"
unknown_key = "ignored"
"#,
    )?;
    assert_eq!(parsed.default_coding_agent.as_deref(), Some("claude"));
    assert_eq!(parsed.default_model.as_deref(), Some("claude-sonnet-4-6"));
    assert!(parsed.lazy_start_coupled_driver);

    let eager = owo_mux_core::parse_shared_defaults_config_toml(
        "[defaults]\nlazy_start_coupled_driver = false\n",
    )?;
    assert!(!eager.lazy_start_coupled_driver);

    let dotted = owo_mux_core::parse_shared_defaults_config_toml(
        r#"
defaults.default_coding_agent = "agy"
defaults.default_model = "gemini-4-neon-low"
defaults.lazy_start_coupled_driver = false
"#,
    )?;
    assert_eq!(dotted.default_coding_agent.as_deref(), Some("agy"));
    assert_eq!(dotted.default_model.as_deref(), Some("gemini-4-neon-low"));
    assert!(!dotted.lazy_start_coupled_driver);

    for bad in [
        "[defaults]\ndefault_coding_agent = \"\"\n",
        "[defaults]\ndefault_coding_agent = \"claude --model opus\"\n",
        "[defaults]\ndefault_model = \"\"\n",
        "[defaults]\ndefault_model = \"--model\"\n",
        "[defaults]\ndefault_model = \"bad model\"\n",
        "[defaults]\nlazy_start_coupled_driver = \"yes\"\n",
    ] {
        assert!(
            owo_mux_core::parse_shared_defaults_config_toml(bad).is_err(),
            "expected error for `{bad}`"
        );
    }

    let tmp_dir = std::env::temp_dir().join(format!(
        "owo-mux-shared-defaults-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;
    let (empty_cfg, empty_err) =
        owo_mux_core::load_shared_defaults_config_from_config_dir(&tmp_dir);
    assert_eq!(empty_cfg, owo_mux_core::OwoSharedDefaultsConfig::default());
    assert!(empty_err.is_none());

    fs::write(
        tmp_dir.join("owo.toml"),
        "[defaults]\ndefault_coding_agent = \"codex\"\ndefault_model = \"gpt-5-codex\"\n",
    )?;
    let (loaded, load_err) = owo_mux_core::load_shared_defaults_config_from_config_dir(&tmp_dir);
    assert!(load_err.is_none());
    assert_eq!(loaded.default_coding_agent.as_deref(), Some("codex"));
    assert_eq!(loaded.default_model.as_deref(), Some("gpt-5-codex"));

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}

#[test]
fn parses_canonical_mux_schema_v1_local_and_host_keys() -> Result<(), HostConfigError> {
    let toml = r#"
        schema_version = 1

        [local]
        default_shell = "/bin/zsh"
        default_agent = "claude"
        default_cwd = "/Users/example/workspace"
        scrollback_lines = 25000
        sticky_sessions = true
        restore_on_launch = true
        auto_respawn_local_pty = false

        [[local.folders]]
        id = "core"
        name = "Core"
        collapsed = false
        color_token = "brass"

        [hosts.buildbox]
        hostname = "buildbox.example.internal"
        user = "builder"
        port = 2222
        identity_file = "/Users/example/.ssh/id_ed25519"
        control_persist_secs = 900
        tmux_binary = "/opt/homebrew/bin/tmux"
        macos_aqua_bootstrap = true
        default_cwd = "/Volumes/Data/src"
    "#;

    let cfg = OwoMuxConfig::parse_toml(toml)?;
    assert_eq!(cfg.resolved_local_host().id, HostId::new(DEFAULT_LOCAL_HOST_ID));
    assert_eq!(cfg.hosts.len(), 1);
    let host = &cfg.hosts[0];
    assert_eq!(host.id, HostId::new("buildbox"));
    assert_eq!(host.label, "buildbox");
    assert_eq!(host.ssh_alias, "buildbox.example.internal");
    assert_eq!(host.control_persist_secs, 900);
    assert_eq!(
        host.default_working_directory.as_deref(),
        Some("/Volumes/Data/src")
    );
    Ok(())
}

#[test]
fn rejects_conflicting_canonical_and_legacy_host_aliases() {
    let both_host_aliases = r#"
        [hosts.buildbox]
        hostname = "buildbox"
        ssh_alias = "buildbox"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(both_host_aliases),
        Err(HostConfigError::Parse { .. })
    ));

    let both_host_aliases_reversed = r#"
        [hosts.buildbox]
        ssh_alias = "buildbox"
        hostname = "other"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(both_host_aliases_reversed),
        Err(HostConfigError::Parse { .. })
    ));

    let both_cwds = r#"
        [hosts.buildbox]
        hostname = "buildbox"
        default_cwd = "/Volumes/Data/a"
        default_working_directory = "/Volumes/Data/b"
    "#;
    assert!(matches!(
        OwoMuxConfig::parse_toml(both_cwds),
        Err(HostConfigError::Parse { .. })
    ));
}

#[test]
fn validates_canonical_schema_field_types_ranges_and_unknown_keys() {
    for bad in [
        "[hosts.buildbox]\nhostname = \"buildbox\"\nport = 0\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nport = 70000\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nport = \"22\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nuser = \"bad user\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nuser = \"\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nidentity_file = \"\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\ntmux_binary = \"\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\nmacos_aqua_bootstrap = \"yes\"\n",
        "[hosts.buildbox]\nhostname = \"-badhost\"\n",
        "[hosts.buildbox]\nhostname = \"buildbox\"\ndefault_cwd = \"\"\n",
        "[hosts.buildbox]\nuser = \"builder\"\n",
        "[local]\nscrollback_lines = 499\n",
        "[local]\nscrollback_lines = 200001\n",
        "[local]\ndefault_agent = \"BAD AGENT\"\n",
        "[local]\ndefault_shell = \"\"\n",
        "[local]\ndefault_cwd = \"\"\n",
        "[local]\nsticky_sessions = \"true\"\n",
        "[local]\nrestore_on_launch = 1\n",
        "[local]\nauto_respawn_local_pty = \"no\"\n",
    ] {
        assert!(
            OwoMuxConfig::parse_toml(bad).is_err(),
            "expected validation error for:\n{bad}"
        );
    }

    assert_eq!(
        OwoMuxConfig::parse_toml("[local]\nnot_a_real_local_key = true\n"),
        Err(HostConfigError::UnknownField {
            host_id: "local".into(),
            field: "not_a_real_local_key".into(),
        })
    );
    assert_eq!(
        OwoMuxConfig::parse_toml("[hosts.buildbox]\nhostname = \"buildbox\"\nnot_a_real_host_key = 1\n"),
        Err(HostConfigError::UnknownField {
            host_id: "buildbox".into(),
            field: "not_a_real_host_key".into(),
        })
    );
}
