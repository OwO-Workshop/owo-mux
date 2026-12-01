use std::path::Path;

use code_buddy_core::{
    CodeBuddyConfig, DEFAULT_CONTROL_PERSIST_SECS, DEFAULT_PAUSE_AFTER_SECS,
    DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL_SECS, DEFAULT_TMUX_SESSION_NAME,
    HostConfigError, HostId, HostKind, RemoteHostConfig, build_host_doctor_command,
    build_remote_tmux_command, build_ssh_control_args, default_control_socket_path,
    render_aqua_launch_agent_plist,
};

#[test]
fn parses_named_host_table_with_sensible_defaults() -> Result<(), HostConfigError> {
    let toml = r#"
        # Primary Mac Mini build workstation
        [hosts.mini]
        label = "Mac Mini"
        ssh_alias = "mini"
        local_forwards = ["1455:localhost:1455"]
        default_working_directory = "/Volumes/Tabletop/Office"
    "#;

    let cfg = CodeBuddyConfig::parse_toml(toml)?;
    assert_eq!(cfg.hosts.len(), 1);
    let mini = &cfg.hosts[0];
    assert_eq!(mini.id, HostId::new("mini"));
    assert_eq!(mini.label, "Mac Mini");
    assert_eq!(mini.ssh_alias, "mini");
    assert_eq!(mini.tmux_socket, None);
    assert_eq!(mini.tmux_session, DEFAULT_TMUX_SESSION_NAME);
    assert!(mini.adopt_existing_sessions);
    assert!(!mini.compression);
    assert_eq!(mini.control_persist_secs, DEFAULT_CONTROL_PERSIST_SECS);
    assert_eq!(
        mini.server_alive_interval_secs,
        DEFAULT_SERVER_ALIVE_INTERVAL_SECS
    );
    assert_eq!(mini.server_alive_count_max, DEFAULT_SERVER_ALIVE_COUNT_MAX);
    assert_eq!(mini.pause_after_secs, DEFAULT_PAUSE_AFTER_SECS);
    assert_eq!(mini.local_forwards, vec!["1455:localhost:1455"]);
    assert_eq!(
        mini.default_working_directory.as_deref(),
        Some("/Volumes/Tabletop/Office")
    );

    let host = mini.to_host();
    assert_eq!(host.id, HostId::new("mini"));
    assert_eq!(host.label, "Mac Mini");
    assert_eq!(
        host.kind,
        HostKind::RemoteSsh {
            alias: "mini".into()
        }
    );
    assert!(host.is_lid_safe);
    Ok(())
}

#[test]
fn parses_array_of_hosts_tables_and_explicit_overrides() -> Result<(), HostConfigError> {
    let toml = r#"
        [[hosts]]
        id = "mini"
        ssh_alias = "mini"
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
    let mini = &cfg.hosts[0];
    assert_eq!(mini.label, "mini");
    assert_eq!(mini.tmux_socket.as_deref(), Some("code-buddy"));
    assert_eq!(mini.tmux_session, "work");
    assert!(!mini.adopt_existing_sessions);
    assert!(mini.compression);
    assert_eq!(mini.control_persist_secs, 900);
    assert_eq!(mini.server_alive_interval_secs, 20);
    assert_eq!(mini.server_alive_count_max, 4);
    assert_eq!(mini.pause_after_secs, 10);
    Ok(())
}

#[test]
fn rejects_missing_required_ssh_alias_duplicate_ids_and_unknown_keys() {
    let missing_alias = r#"
        [hosts.mini]
        label = "Mac Mini"
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(missing_alias),
        Err(HostConfigError::MissingRequiredField {
            host_id: "mini".into(),
            field: "ssh_alias",
        })
    );

    let duplicate_ids = r#"
        [hosts.mini]
        ssh_alias = "mini"
        [hosts.mini]
        ssh_alias = "mini2"
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(duplicate_ids),
        Err(HostConfigError::DuplicateHostId("mini".into()))
    );

    let unknown_field = r#"
        [hosts.mini]
        ssh_alias = "mini"
        typo_key = true
    "#;
    assert_eq!(
        CodeBuddyConfig::parse_toml(unknown_field),
        Err(HostConfigError::UnknownField {
            host_id: "mini".into(),
            field: "typo_key".into(),
        })
    );
}

#[test]
fn missing_config_file_returns_empty_config_not_error() -> Result<(), HostConfigError> {
    let nonexistent = Path::new("/tmp/code-buddy-nonexistent-config-file-14.toml");
    let cfg = CodeBuddyConfig::load_from_path(nonexistent)?;
    assert!(cfg.hosts.is_empty());
    Ok(())
}

#[test]
fn builds_openssh_control_persist_args_and_rejects_option_injection() -> Result<(), HostConfigError>
{
    let host = RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini")?;
    let remote_cmd = build_remote_tmux_command(&host)?;
    assert!(remote_cmd.contains("/opt/homebrew/bin"));
    assert!(remote_cmd.contains("exec tmux -C new-session -A -s 'code-buddy'"));

    let sock = default_control_socket_path(&host.id);
    assert!(sock.to_string_lossy().len() < 100);

    let args = build_ssh_control_args(&host, "/tmp/cb-mini.sock", &remote_cmd)?;
    assert_eq!(args[0], "-T");
    assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", "ControlPath=/tmp/cb-mini.sock"])
    );
    assert!(args.windows(2).any(|w| w == ["-o", "ControlPersist=600"]));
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
    let sep_pos = args.iter().position(|a| a == "--");
    assert_eq!(
        sep_pos.map(|i| &args[i + 1..]),
        Some(&["mini".to_string(), remote_cmd][..])
    );

    // Reject option injection via leading dash in ssh_alias.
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
fn renders_aqua_launch_agent_plist_and_doctor_command() -> Result<(), HostConfigError> {
    let plist = render_aqua_launch_agent_plist("/opt/homebrew/bin/tmux", "code-buddy", None);
    assert!(plist.contains("<key>LimitLoadToSessionType</key>"));
    assert!(plist.contains("<string>Aqua</string>"));
    assert!(plist.contains("<string>/opt/homebrew/bin/tmux</string>"));
    assert!(plist.contains("<string>code-buddy</string>"));

    let host = RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini")?;
    let doctor = build_host_doctor_command(&host)?;
    assert!(doctor.contains("tmux -V"));
    assert!(doctor.contains("security show-keychain-info"));
    Ok(())
}
