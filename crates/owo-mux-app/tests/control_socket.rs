use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Serializes macOS `UnixListener::bind` stale-socket fixture creation against concurrent `Command::spawn`
/// calls so a spawned child cannot inherit a pre-`FIOCLEX` listening FD and keep a "stale" socket alive.
static STALE_SOCKET_SPAWN_GUARD: RwLock<()> = RwLock::new(());

fn create_stale_socket(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let _write_guard = STALE_SOCKET_SPAWN_GUARD
        .write()
        .map_err(|_| "stale socket guard poisoned")?;
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    drop(listener);
    Ok(())
}

use owo_mux_app::LocalPtySessionBackend;
use owo_mux_app::control_socket::{
    CliCommand, CliError, UnixControlClient, UnixControlListener, parse_cli_args,
    probe_control_socket_health, probe_control_socket_health_with_timeout,
    resolve_launch_env_overrides, verify_peer_euid,
};
use owo_mux_core::{
    ActivePtyPidSnapshot, ControlCommand, ControlError, ControlServer, CycleDirection,
    DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS, HealthStatus, HostId, JSONRPC_CAPABILITY_DENIED,
    JsonValue, McpPolicy, NotificationSettingsUpdate, SessionBackend, SessionId,
    SessionOutputEvent, SessionSpawnConfig, SessionStatus, SettingsTab, SimControlServer,
    StatusBarSettingsUpdate, TerminalCursorStyle, TerminalPalettePreset, TerminalSettingsUpdate,
    TerminalSize, TicketId, UiHeartbeat, UiNavigationTarget, current_epoch_ms,
    handle_control_socket_line, parse_json,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct ShortTempDir {
    path: PathBuf,
}

impl ShortTempDir {
    /// Creates a short temporary directory under `/tmp` so nested Unix sockets stay well under macOS's 104-byte `sun_path`.
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
            % 1_000_000_000;
        let path = PathBuf::from(format!("/tmp/cb18-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn spawn_sim_listener(
    socket_path: PathBuf,
    policy: McpPolicy,
    sim: Arc<Mutex<SimControlServer>>,
) -> Result<UnixControlListener, ControlError> {
    UnixControlListener::bind(socket_path, policy, move |command| {
        let mut guard = sim
            .lock()
            .map_err(|_| ControlError::ExecutionFailed("sim server mutex poisoned".into()))?;
        guard.execute(command)
    })
}

#[test]
fn cli_argument_parser_handles_macos_psn_flags_and_rejects_retired_subcommands() -> TestResult {
    assert_eq!(
        parse_cli_args(["owo-mux".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: None,
            headless: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "-psn_0_123456".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: None,
            headless: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "--allow-orchestrate".into(),
            "--headless".into(),
            "--socket=/tmp/cb.sock".into(),
        ])?,
        CliCommand::LaunchApp {
            allow_orchestrate: Some(true),
            headless: true,
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--no-orchestrate".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: Some(false),
            headless: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--socket".into(), "/tmp/cb.sock".into(),])?,
        CliCommand::LaunchApp {
            allow_orchestrate: None,
            headless: false,
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        resolve_launch_env_overrides(None, false, Some(" /tmp/env.sock "), Some("1")),
        (Some(PathBuf::from("/tmp/env.sock")), true)
    );
    assert_eq!(
        resolve_launch_env_overrides(
            Some(PathBuf::from("/tmp/cli.sock")),
            true,
            Some("/tmp/env.sock"),
            Some("0"),
        ),
        (Some(PathBuf::from("/tmp/cli.sock")), true)
    );
    assert_eq!(
        resolve_launch_env_overrides(None, false, Some("   "), Some("false")),
        (None, false)
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--help".into()])?,
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "--socket".into(),
            "--allow-orchestrate".into()
        ]),
        Err(CliError::MissingValue("--socket"))
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--bogus".into()]),
        Err(CliError::UnknownArgument {
            command: "owo-mux",
            argument: "--bogus".into(),
        })
    );
    for retired in ["ctl", "health", "mcp"] {
        assert_eq!(
            parse_cli_args(["owo-mux".into(), retired.into()]),
            Err(CliError::UnknownArgument {
                command: "owo-mux",
                argument: retired.into(),
            })
        );
    }

    let usage = owo_mux_app::control_socket::cli_usage_text();
    assert!(usage.contains("--headless"), "{usage}");
    assert!(usage.contains("OWO_MUX_SOCKET_PATH"), "{usage}");
    assert!(usage.contains("owo mux <action>"), "{usage}");
    assert!(usage.contains("owo health --service mux"), "{usage}");
    assert!(usage.contains("owo mcp --service mux"), "{usage}");

    let bin = env!("CARGO_BIN_EXE_owo-mux");
    let help_out = Command::new(bin).arg("--help").output()?;
    assert_eq!(help_out.status.code(), Some(0));
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_stdout.contains("owo mux <action>"), "{help_stdout}");

    for retired in ["ctl", "health", "mcp"] {
        let out = Command::new(bin).arg(retired).output()?;
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected retired subcommand `{retired}` to exit 2, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

#[test]
fn unix_socket_enforces_0600_mode_cleans_stale_protects_live_rejects_symlinks_and_unlinks()
-> TestResult {
    let dir = ShortTempDir::new("perm")?;
    let nested_dir = dir.path().join("app-support");
    let socket_path = nested_dir.join("control.sock");

    fs::create_dir_all(&nested_dir)?;
    create_stale_socket(&socket_path)?;
    assert!(socket_path.exists());

    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    {
        let _listener =
            spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

        let dir_mode = fs::metadata(&nested_dir)?.permissions().mode() & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "dedicated parent dir must be user-only 0o700"
        );

        let sock_mode = fs::metadata(&socket_path)?.permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600, "control.sock must be user-only 0o600");

        let second =
            spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim));
        assert!(matches!(second, Err(ControlError::AlreadyListening { .. })));

        let mut client = UnixControlClient::new(socket_path.clone());
        let panels = client.execute(ControlCommand::ListPanels)?;
        assert_eq!(
            panels
                .get("panels")
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(6)
        );
    }

    assert!(!socket_path.exists());

    fs::write(&socket_path, b"not a socket")?;
    let unsafe_bind =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim));
    assert!(matches!(
        unsafe_bind,
        Err(ControlError::UnsafeSocketPath { .. })
    ));
    assert_eq!(fs::read(&socket_path)?, b"not a socket");
    fs::remove_file(&socket_path)?;

    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, b"keep me")?;
    symlink(&decoy, &socket_path)?;
    let symlink_bind =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim));
    assert!(matches!(
        symlink_bind,
        Err(ControlError::UnsafeSocketPath { .. })
    ));
    assert_eq!(fs::read(&decoy)?, b"keep me");
    Ok(())
}

#[test]
fn raw_socket_client_cannot_bypass_server_fail_closed_orchestrate_gate() -> TestResult {
    let dir = ShortTempDir::new("raw")?;
    let socket_path = dir.path().join("control.sock");
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let _listener = spawn_sim_listener(
        socket_path.clone(),
        McpPolicy::with_orchestrate(false),
        Arc::clone(&sim),
    )?;

    let mut stream = UnixStream::connect(&socket_path)?;
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":99,"method":"tools/call","params":{{"name":"send_keys","arguments":{{"session_id":1,"text":"echo pwned","enter":true}}}}}}"#
    )?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    let response = parse_json(line.trim())?;
    assert_eq!(
        response
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
    assert_eq!(
        guard
            .runtime()
            .session_backend()
            .written_input(SessionId::new(1)),
        Some(&b""[..])
    );
    Ok(())
}

#[test]
fn health_endpoint_is_non_blocking_when_dispatcher_is_wedged_and_detects_stalled_heartbeat()
-> TestResult {
    let dir = ShortTempDir::new("health-nb")?;
    let socket_path = dir.path().join("control.sock");
    let sock_str = socket_path.to_string_lossy().into_owned();

    let heartbeat = Arc::new(UiHeartbeat::new(
        Some(current_epoch_ms()),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    ));

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let dispatcher_exited = Arc::new(AtomicBool::new(false));
    let dispatcher_exited_clone = Arc::clone(&dispatcher_exited);

    let _listener = UnixControlListener::bind_with_heartbeat(
        socket_path.clone(),
        McpPolicy::with_orchestrate(true),
        Arc::clone(&heartbeat),
        move |_cmd| {
            let _ = entered_tx.send(());
            if let Ok(guard) = release_rx.lock() {
                let _ = guard.recv_timeout(Duration::from_secs(10));
            }
            dispatcher_exited_clone.store(true, Ordering::SeqCst);
            Ok(JsonValue::Object(BTreeMap::new()))
        },
    )?;

    let blocked_sock = socket_path.clone();
    let blocked_client = thread::spawn(move || {
        let mut client = UnixControlClient::new(blocked_sock);
        let _ = client.execute(ControlCommand::Activate);
    });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "blocked client did not enter dispatcher")?;

    let probe_started = Instant::now();
    let direct_report = probe_control_socket_health(&socket_path);
    assert!(
        probe_started.elapsed() < Duration::from_millis(500),
        "in-process health probe took too long ({:?})",
        probe_started.elapsed()
    );
    assert_eq!(direct_report.status, HealthStatus::Ok);
    assert!(
        !dispatcher_exited.load(Ordering::SeqCst),
        "dispatcher should still be wedged when health probe returns"
    );

    let ok_json = direct_report.to_json();
    assert_eq!(
        ok_json.get("status").and_then(JsonValue::as_str),
        Some("ok")
    );
    assert_eq!(
        ok_json.get("pid").and_then(JsonValue::as_u64),
        Some(u64::from(std::process::id()))
    );
    assert_eq!(
        ok_json.get("socket_path").and_then(JsonValue::as_str),
        Some(sock_str.as_str())
    );
    assert_eq!(
        ok_json
            .get("allow_orchestrate")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        ok_json
            .get("heartbeat_age_ms")
            .and_then(JsonValue::as_u64)
            .is_some()
    );
    assert_eq!(
        ok_json.get("version").and_then(JsonValue::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );

    let stale_beat =
        current_epoch_ms().saturating_sub(DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS + 1_500);
    heartbeat.record_beat(stale_beat);
    let stalled_report = probe_control_socket_health(&socket_path);
    assert!(!stalled_report.status.is_healthy());
    let stalled_json = stalled_report.to_json();
    assert_eq!(
        stalled_json.get("status").and_then(JsonValue::as_str),
        Some("ui_stalled")
    );
    assert!(
        stalled_json
            .get("heartbeat_age_ms")
            .and_then(JsonValue::as_u64)
            .is_some_and(|age| age > DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS)
    );

    let _ = release_tx.send(());
    blocked_client
        .join()
        .map_err(|_| "blocked client thread panicked")?;
    Ok(())
}

#[test]
fn health_probe_succeeds_via_overflow_pool_when_all_general_client_slots_are_saturated()
-> TestResult {
    let dir = ShortTempDir::new("health-sat")?;
    let socket_path = dir.path().join("control.sock");
    let stale_beat =
        current_epoch_ms().saturating_sub(DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS + 2_000);
    let heartbeat = Arc::new(UiHeartbeat::new(
        Some(stale_beat),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    ));

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let release = Arc::new(AtomicBool::new(false));
    let release_for_dispatch = Arc::clone(&release);

    let _listener = UnixControlListener::bind_with_heartbeat(
        socket_path.clone(),
        McpPolicy::default(),
        Arc::clone(&heartbeat),
        move |_cmd| {
            let _ = entered_tx.send(());
            let deadline = Instant::now() + Duration::from_secs(5);
            while !release_for_dispatch.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(JsonValue::Object(BTreeMap::new()))
        },
    )?;

    const GENERAL_SLOTS: usize = 16;
    let mut blocked_threads = Vec::with_capacity(GENERAL_SLOTS);
    for _ in 0..GENERAL_SLOTS {
        let sock = socket_path.clone();
        blocked_threads.push(thread::spawn(move || {
            let mut client = UnixControlClient::new(sock);
            let _ = client.execute(ControlCommand::Activate);
        }));
    }
    for _ in 0..GENERAL_SLOTS {
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "timed out waiting for all 16 clients to enter dispatcher")?;
    }

    let report = probe_control_socket_health(&socket_path);
    assert_eq!(report.status, HealthStatus::UiStalled);
    assert_eq!(report.pid, Some(std::process::id()));
    assert!(
        report
            .heartbeat_age_ms
            .is_some_and(|age| age > DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS)
    );

    let mut extra_client = UnixControlClient::new(socket_path.clone());
    assert!(extra_client.execute(ControlCommand::Activate).is_err());

    release.store(true, Ordering::Release);
    for handle in blocked_threads {
        handle
            .join()
            .map_err(|_| "saturated blocked client thread panicked")?;
    }
    Ok(())
}

#[test]
fn health_probe_reports_not_running_disabled_timeout_and_unsafe_socket_without_hanging()
-> TestResult {
    let dir = ShortTempDir::new("health-states")?;

    let missing_sock = dir.path().join("missing.sock");
    let missing_report = probe_control_socket_health(&missing_sock);
    assert_eq!(missing_report.status, HealthStatus::NotRunning);

    let stale_sock = dir.path().join("stale.sock");
    create_stale_socket(&stale_sock)?;
    let stale_report = probe_control_socket_health(&stale_sock);
    assert_eq!(stale_report.status, HealthStatus::NotRunning);

    let legacy_sock = dir.path().join("legacy.sock");
    let legacy_listener = UnixListener::bind(&legacy_sock)?;
    fs::set_permissions(&legacy_sock, Permissions::from_mode(0o600))?;
    let legacy_thread = thread::spawn(move || {
        if let Ok((stream, _)) = legacy_listener.accept()
            && let Ok(mut writer) = stream.try_clone()
        {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                let reply = handle_control_socket_line(&line, McpPolicy::default(), |_cmd| {
                    Ok(JsonValue::Object(BTreeMap::new()))
                });
                let _ = writeln!(writer, "{reply}");
                let _ = writer.flush();
            }
        }
    });
    let legacy_report = probe_control_socket_health(&legacy_sock);
    assert_eq!(legacy_report.status, HealthStatus::Disabled);
    legacy_thread
        .join()
        .map_err(|_| "legacy listener thread panicked")?;

    let silent_sock = dir.path().join("silent.sock");
    let silent_listener = UnixListener::bind(&silent_sock)?;
    fs::set_permissions(&silent_sock, Permissions::from_mode(0o600))?;
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let silent_thread = thread::spawn(move || {
        if let Ok((_stream, _)) = silent_listener.accept() {
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        }
    });
    let probe_start = Instant::now();
    let timeout_report =
        probe_control_socket_health_with_timeout(&silent_sock, Duration::from_millis(150));
    assert!(
        probe_start.elapsed() < Duration::from_secs(1),
        "health probe exceeded tight timeout ({:?})",
        probe_start.elapsed()
    );
    assert_eq!(timeout_report.status, HealthStatus::UiStalled);
    let _ = done_tx.send(());
    silent_thread
        .join()
        .map_err(|_| "silent listener thread panicked")?;

    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, b"not a socket")?;
    let symlink_sock = dir.path().join("symlink.sock");
    symlink(&decoy, &symlink_sock)?;
    let unsafe_report = probe_control_socket_health(&symlink_sock);
    assert_eq!(unsafe_report.status, HealthStatus::Error);
    Ok(())
}

#[test]
fn peer_euid_check_accepts_owner_and_rejects_mismatched_uids() {
    assert!(owo_mux_app::control_socket::check_peer_euid_match(501, 501).is_ok());
    assert!(owo_mux_app::control_socket::check_peer_euid_match(0, 501).is_err());
    assert!(owo_mux_app::control_socket::check_peer_euid_match(502, 501).is_err());
}

#[test]
fn peer_euid_verification_accepts_same_uid_unix_stream() -> TestResult {
    let (stream_a, _stream_b) = UnixStream::pair()?;
    verify_peer_euid(&stream_a).map_err(|err| format!("expected same-UID pair to pass: {err}"))?;
    Ok(())
}

#[test]
fn ctl_call_pty_ancestry_guard_blocks_orchestrate_from_pty_and_allows_external_and_opt_in()
-> TestResult {
    let tmp = ShortTempDir::new("pty-guard")?;
    let pty_sock = tmp.path().join("pty.sock");
    let poisoned_sock = tmp.path().join("poisoned.sock");
    let optin_sock = tmp.path().join("optin.sock");
    let ext_sock = tmp.path().join("ext.sock");

    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let self_pid = std::process::id();
    let pty_pids: Arc<dyn Fn() -> Option<HashSet<u32>> + Send + Sync> =
        Arc::new(move || Some([self_pid].into_iter().collect()));

    let restrictive_pty_policy = McpPolicy {
        allow_orchestrate: false,
        deny_pty_descendants: true,
        ..McpPolicy::default()
    };
    let sim_for_pty = Arc::clone(&sim);
    let _pty_listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        pty_sock.clone(),
        restrictive_pty_policy,
        Arc::new(UiHeartbeat::new_now()),
        Arc::clone(&pty_pids),
        move |cmd| {
            let mut guard = sim_for_pty
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;

    let mut pty_client = UnixControlClient::new(pty_sock.clone());
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::SendKeys {
            session_id: None,
            text: "hi".into(),
            keys: Vec::new(),
            enter: true,
            bracketed_paste: false,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::ReadTerminal {
            session_id: None,
            scrollback_lines: None,
            offset: None,
            format: owo_mux_core::TerminalOutputFormat::Plain,
            copy_to_clipboard: false,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::CreateSession {
            host_id: None,
            title: Some("blocked".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: None,
            activate: false,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::CloseSession { session_id: None }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::DispatchTicket {
            ticket_id: TicketId::new("owo-workshop/owo-mux#222"),
            host_id: None,
            agent: None,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::Quit),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::UpdateSettings {
            theme_preset: None,
            custom_palette_id: None,
            attention_color: None,
            icon_pack: None,
            custom_buddy_id: None,
            apply_to_all: false,
            show_inline_buddies: None,
            default_sidebar_mode: None,
            terminal_font_size_px: None,
            ambient_visible: None,
            ambient_preset: None,
            custom_ambient_id: None,
            dangerously_skip_permissions: Some(true),
            confirm_close_session: None,
            keep_alive_enabled: None,
            debug_mode: None,
            notifications: NotificationSettingsUpdate::default(),
            status_bar: StatusBarSettingsUpdate::default(),
            terminal: Box::default(),
            reset_terminal_defaults: false,
            speak_tab_mode: None,
            control_tile_hidden: None,
            local_buddy_pack: None,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));

    assert!(
        pty_client
            .execute_ctl(ControlCommand::FocusNextAttention { activate: false })
            .is_ok()
    );
    assert!(
        pty_client
            .execute_ctl(ControlCommand::CycleSession {
                direction: CycleDirection::Next,
                activate: false,
            })
            .is_ok()
    );

    let sim_for_poisoned = Arc::clone(&sim);
    let poisoned_pids: Arc<dyn Fn() -> Option<HashSet<u32>> + Send + Sync> = Arc::new(|| None);
    let _poisoned_listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        poisoned_sock.clone(),
        restrictive_pty_policy,
        Arc::new(UiHeartbeat::new_now()),
        poisoned_pids,
        move |cmd| {
            let mut guard = sim_for_poisoned
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;
    let mut poisoned_client = UnixControlClient::new(poisoned_sock);
    assert!(matches!(
        poisoned_client.execute_ctl(ControlCommand::CreateSession {
            host_id: None,
            title: Some("poisoned-fail-closed".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: None,
            activate: false,
        }),
        Err(ControlError::CapabilityDenied { .. })
    ));

    let sim_for_optin = Arc::clone(&sim);
    let _optin_listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        optin_sock.clone(),
        McpPolicy::with_orchestrate(true),
        Arc::new(UiHeartbeat::new_now()),
        pty_pids,
        move |cmd| {
            let mut guard = sim_for_optin
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;
    let mut optin_client = UnixControlClient::new(optin_sock);
    assert!(
        optin_client
            .execute_ctl(ControlCommand::CreateSession {
                host_id: None,
                title: Some("optin-ok".into()),
                working_directory: None,
                program: None,
                args: Vec::new(),
                agent_profile: None,
                folder_id: None,
                activate: false,
            })
            .is_ok()
    );

    let sim_for_ext = Arc::clone(&sim);
    let empty_pids: Arc<dyn Fn() -> Option<HashSet<u32>> + Send + Sync> =
        Arc::new(|| Some(HashSet::new()));
    let _ext_listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        ext_sock.clone(),
        McpPolicy::default(),
        Arc::new(UiHeartbeat::new_now()),
        empty_pids,
        move |cmd| {
            let mut guard = sim_for_ext
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;
    let mut ext_client = UnixControlClient::new(ext_sock);
    assert!(
        ext_client
            .execute_ctl(ControlCommand::CreateSession {
                host_id: None,
                title: Some("helper-ok".into()),
                working_directory: None,
                program: None,
                args: Vec::new(),
                agent_profile: None,
                folder_id: None,
                activate: false,
            })
            .is_ok()
    );

    Ok(())
}

#[test]
fn real_local_pty_child_cannot_invoke_orchestrate_ctl_call_when_allow_orchestrate_false()
-> TestResult {
    let tmp = ShortTempDir::new("real-pty-guard")?;
    let sock_path = tmp.path().join("control.sock");
    let sock_str = sock_path.to_string_lossy().into_owned();

    let mut pty_backend = LocalPtySessionBackend::new();
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let sim_for_listener = Arc::clone(&sim);
    let _listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        sock_path.clone(),
        McpPolicy {
            allow_orchestrate: false,
            deny_pty_descendants: true,
            ..McpPolicy::default()
        },
        Arc::new(UiHeartbeat::new_now()),
        pty_backend.active_pty_pids_provider(),
        move |cmd| {
            let mut guard = sim_for_listener
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;

    let run_in_pty = |backend: &mut LocalPtySessionBackend,
                      session_id: SessionId,
                      program: &str,
                      args: &[&str]|
     -> Result<(Option<i32>, String), Box<dyn std::error::Error>> {
        backend.spawn_session(SessionSpawnConfig {
            session_id,
            host_id: HostId::new("local"),
            title: Some("pty-guard-test".to_string()),
            working_directory: None,
            program: Some(program.to_string()),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            initial_size: TerminalSize::new(120, 24, 8, 16)?,
            extra_env: Default::default(),
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        let mut exit_code = None;
        while Instant::now() < deadline {
            for event in backend.poll_events() {
                match event {
                    SessionOutputEvent::Output { bytes, .. } => output.extend_from_slice(&bytes),
                    SessionOutputEvent::Exited {
                        exit_code: code, ..
                    } => {
                        exit_code = code;
                    }
                    SessionOutputEvent::Error { message, .. } => {
                        return Err(format!("PTY child error: {message}").into());
                    }
                }
            }
            if exit_code.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = backend.close_session(session_id);
        Ok((exit_code, String::from_utf8_lossy(&output).into_owned()))
    };

    let rpc_py = r#"import json, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.sendall((sys.argv[2] + "\n").encode("utf-8"))
resp = s.recv(65536).decode("utf-8")
s.close()
print(resp, end="")
data = json.loads(resp)
sys.exit(1 if "error" in data else 0)
"#;
    let create_req = r#"{"jsonrpc":"2.0","id":1,"method":"ctl/call","params":{"name":"create_session","arguments":{"title":"from-pty","activate":false}}}"#;
    let (denied_exit, denied_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(101),
        "python3",
        &["-I", "-c", rpc_py, &sock_str, create_req],
    )?;
    assert_ne!(
        denied_exit,
        Some(0),
        "expected PTY child ctl/call create_session to fail, output: {denied_out}"
    );
    assert!(
        denied_out.contains("orchestrate")
            || denied_out.contains("denied")
            || denied_out.contains("-32001"),
        "expected capability denial in PTY output, got: {denied_out}"
    );

    let next_att_req = r#"{"jsonrpc":"2.0","id":1,"method":"ctl/call","params":{"name":"focus_next_attention","arguments":{"activate":false}}}"#;
    let (allowed_exit, allowed_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(102),
        "python3",
        &["-I", "-c", rpc_py, &sock_str, next_att_req],
    )?;
    assert_eq!(
        allowed_exit,
        Some(0),
        "expected PTY child ctl/call focus_next_attention to succeed, output: {allowed_out}"
    );

    let send_req = r#"{"jsonrpc":"2.0","id":1,"method":"ctl/call","params":{"name":"send_keys","arguments":{"text":"pwn","enter":true}}}"#;
    let (grandchild_exit, grandchild_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(103),
        "/bin/sh",
        &[
            "-c",
            r#"python3 -I -c "$1" "$2" "$3""#,
            "sh",
            rpc_py,
            &sock_str,
            send_req,
        ],
    )?;
    assert_ne!(
        grandchild_exit,
        Some(0),
        "expected PTY grandchild ctl/call send_keys to fail, output: {grandchild_out}"
    );
    assert!(
        grandchild_out.contains("orchestrate")
            || grandchild_out.contains("denied")
            || grandchild_out.contains("-32001"),
        "expected capability denial in PTY grandchild output, got: {grandchild_out}"
    );

    let mut ext_client = UnixControlClient::new(sock_path);
    assert!(
        ext_client
            .execute_ctl(ControlCommand::CreateSession {
                host_id: None,
                title: Some("from-external".into()),
                working_directory: None,
                program: None,
                args: Vec::new(),
                agent_profile: None,
                folder_id: None,
                activate: false,
            })
            .is_ok()
    );

    Ok(())
}

#[test]
fn ctl_terminal_settings_themes_ghostty_import_and_settings_tab_round_trip_over_unix_socket()
-> TestResult {
    let dir = ShortTempDir::new("term-ctl")?;
    let sock = dir.path().join("control.sock");
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let sim_cb = Arc::clone(&sim);
    let _listener = UnixControlListener::bind(sock.clone(), McpPolicy::default(), move |cmd| {
        let mut guard = sim_cb
            .lock()
            .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
        guard.execute(cmd)
    })?;
    let mut client = UnixControlClient::new(sock);

    let set_cmd = ControlCommand::UpdateSettings {
        theme_preset: None,
        custom_palette_id: None,
        attention_color: None,
        icon_pack: None,
        custom_buddy_id: None,
        apply_to_all: false,
        show_inline_buddies: None,
        default_sidebar_mode: None,
        terminal_font_size_px: None,
        ambient_visible: None,
        ambient_preset: None,
        custom_ambient_id: None,
        dangerously_skip_permissions: None,
        confirm_close_session: None,
        keep_alive_enabled: None,
        debug_mode: None,
        notifications: NotificationSettingsUpdate::default(),
        status_bar: StatusBarSettingsUpdate::default(),
        terminal: Box::new(TerminalSettingsUpdate {
            font_family: Some("Fira Code".into()),
            ansi_palette_preset: Some(TerminalPalettePreset::TokyoNight),
            cursor_style: Some(TerminalCursorStyle::Underline),
            ..TerminalSettingsUpdate::default()
        }),
        reset_terminal_defaults: false,
        speak_tab_mode: None,
        control_tile_hidden: None,
        local_buddy_pack: None,
    };
    let updated = client.execute_ctl(set_cmd)?;
    assert_eq!(
        updated
            .get("terminal")
            .and_then(|t| t.get("font_family"))
            .and_then(JsonValue::as_str),
        Some("Fira Code")
    );
    assert_eq!(
        updated
            .get("terminal")
            .and_then(|t| t.get("ansi_palette_preset"))
            .and_then(JsonValue::as_str),
        Some("tokyo_night")
    );

    let themes = client.execute_ctl(ControlCommand::ListTerminalThemes)?;
    assert_eq!(
        themes.get("active_preset").and_then(JsonValue::as_str),
        Some("tokyo_night")
    );
    assert_eq!(
        themes
            .get("presets")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(11)
    );

    let ghostty_path = dir.path().join("ghostty.conf");
    fs::write(
        &ghostty_path,
        "font-family = JetBrains Mono\nfont-size = 18\ntheme = Gruvbox Dark\n",
    )?;
    let dry = client.execute_ctl(ControlCommand::ImportGhosttyConfig {
        path: Some(ghostty_path.display().to_string()),
        content: None,
        dry_run: true,
    })?;
    assert_eq!(dry.get("applied").and_then(JsonValue::as_bool), Some(false));
    assert_eq!(
        dry.get("settings")
            .and_then(|s| s.get("terminal"))
            .and_then(|t| t.get("ansi_palette_preset"))
            .and_then(JsonValue::as_str),
        Some("gruvbox_dark")
    );

    let still_tokyo = client.execute_ctl(ControlCommand::GetSettings)?;
    assert_eq!(
        still_tokyo
            .get("terminal")
            .and_then(|t| t.get("ansi_palette_preset"))
            .and_then(JsonValue::as_str),
        Some("tokyo_night")
    );

    let applied = client.execute_ctl(ControlCommand::ImportGhosttyConfig {
        path: Some(ghostty_path.display().to_string()),
        content: None,
        dry_run: false,
    })?;
    assert_eq!(
        applied.get("applied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        applied
            .get("settings")
            .and_then(|s| s.get("terminal_font_size_px"))
            .and_then(JsonValue::as_i64),
        Some(18)
    );

    let symlink_path = dir.path().join("ghostty-link.conf");
    symlink(&ghostty_path, &symlink_path)?;
    let symlink_res = client.execute_ctl(ControlCommand::ImportGhosttyConfig {
        path: Some(symlink_path.display().to_string()),
        content: None,
        dry_run: true,
    })?;
    assert_eq!(
        symlink_res.get("applied").and_then(JsonValue::as_bool),
        Some(false)
    );
    let dir_symlink_path = dir.path().join("ghostty-dir-link");
    symlink(dir.path(), &dir_symlink_path)?;
    let dir_symlink_res = client.execute_ctl(ControlCommand::ImportGhosttyConfig {
        path: Some(dir_symlink_path.display().to_string()),
        content: None,
        dry_run: false,
    });
    assert!(matches!(
        dir_symlink_res,
        Err(ControlError::ExecutionFailed(_))
    ));

    let nav = client.execute_ctl(ControlCommand::NavigateUi {
        target: UiNavigationTarget::Settings {
            open: true,
            tab: Some(SettingsTab::Terminal),
        },
    })?;
    assert_eq!(
        nav.get("ui")
            .and_then(|u| u.get("settings_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        nav.get("ui")
            .and_then(|u| u.get("settings_tab"))
            .and_then(JsonValue::as_str),
        Some("terminal")
    );

    Ok(())
}

#[test]
fn control_socket_watch_stage_streams_initial_and_changed_ndjson_and_unsubscribes_on_disconnect()
-> TestResult {
    use owo_mux_app::macos_window::{
        CocoaRect, FrontmostAppInfo, StageLocalBounds, StageRectHub, WindowStageMetrics,
    };
    use owo_mux_core::{ExternalAppTarget, encode_control_watch_stage_request};

    let tmp = ShortTempDir::new("watch-stage")?;
    let socket_path = tmp.path().join("control.sock");
    let hub = Arc::new(StageRectHub::new(1000));
    let s1 = SessionId::new(1);
    let s2 = SessionId::new(2);
    let ext_target = ExternalAppTarget::new(
        Some("com.example.monitor".into()),
        Some("Render Monitor".into()),
        Some(5150),
        None,
    )?;

    hub.update_window_metrics(WindowStageMetrics {
        content_cocoa_frame: CocoaRect {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 872.0,
        },
        primary_screen_height: 900.0,
        mux_visible: true,
        native_fullscreen: false,
    });
    hub.update_stage_local_bounds(StageLocalBounds {
        x: 240.0,
        y: 0.0,
        width: 1200.0,
        height: 848.0,
    });
    hub.update_frontmost(FrontmostAppInfo {
        pid: Some(1000),
        bundle_id: Some("com.owo.mux".into()),
    });
    hub.update_sessions(Some(s1), [(s1, None), (s2, Some(ext_target.clone()))]);

    let _listener = UnixControlListener::bind_with_heartbeat_pty_pids_and_stage_hub(
        socket_path.clone(),
        McpPolicy::default(),
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(|| Some(HashSet::new())),
        Some(Arc::clone(&hub)),
        |_cmd| {
            Err(ControlError::ExecutionFailed(
                "unused in stream test".into(),
            ))
        },
    )?;

    let mut stream = UnixStream::connect(&socket_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let req = encode_control_watch_stage_request(1, s2);
    writeln!(stream, "{req}")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    assert!(n > 0);
    let initial = parse_json(line.trim())?;
    assert_eq!(
        initial.get("session_id").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        initial.get("selected").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        initial.get("mux_visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        initial.get("mux_frontmost").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        initial
            .get("native_fullscreen")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(initial.get("x").and_then(JsonValue::as_i64), Some(240));
    assert_eq!(initial.get("y").and_then(JsonValue::as_i64), Some(28));
    assert_eq!(initial.get("width").and_then(JsonValue::as_u64), Some(1200));
    assert_eq!(initial.get("height").and_then(JsonValue::as_u64), Some(848));
    assert_eq!(hub.subscriber_count(), 1);

    hub.update_sessions(Some(s2), [(s1, None), (s2, Some(ext_target.clone()))]);
    line.clear();
    assert!(reader.read_line(&mut line)? > 0);
    let selected = parse_json(line.trim())?;
    assert_eq!(
        selected.get("selected").and_then(JsonValue::as_bool),
        Some(true)
    );

    hub.update_frontmost(FrontmostAppInfo {
        pid: Some(9999),
        bundle_id: Some("com.example.other".into()),
    });
    line.clear();
    assert!(reader.read_line(&mut line)? > 0);
    let unfocused = parse_json(line.trim())?;
    assert_eq!(
        unfocused.get("mux_frontmost").and_then(JsonValue::as_bool),
        Some(false)
    );

    drop(reader);
    let deadline = Instant::now() + Duration::from_secs(2);
    while hub.subscriber_count() != 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        hub.subscriber_count(),
        0,
        "closing watch-stage socket must immediately drop subscriber without extra events"
    );

    let mut unknown_out = Vec::new();
    let unknown_err = UnixControlClient::new(socket_path.clone())
        .watch_stage_to_writer(SessionId::new(999), &mut unknown_out);
    assert!(unknown_err.is_err());

    let hub_for_close = Arc::clone(&hub);
    let client_socket = socket_path;
    let client_handle = thread::spawn(move || -> Result<Vec<String>, ControlError> {
        let mut buf = Vec::new();
        UnixControlClient::new(client_socket).watch_stage_to_writer(s2, &mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        Ok(text.lines().map(ToString::to_string).collect())
    });

    let wait_sub_deadline = Instant::now() + Duration::from_secs(2);
    while hub_for_close.subscriber_count() == 0 && Instant::now() < wait_sub_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(hub_for_close.subscriber_count(), 1);
    hub_for_close.update_sessions(Some(s1), [(s1, None)]);

    let streamed_lines = client_handle
        .join()
        .map_err(|_| "watch-stage client thread panicked")??;
    assert_eq!(streamed_lines.len(), 1);
    assert_eq!(hub.subscriber_count(), 0);
    Ok(())
}

#[test]
fn ctl_app_socket_round_trip() -> TestResult {
    let tmp = ShortTempDir::new("ctl-app")?;
    let sock_path = tmp.path().join("control.sock");
    let apps = owo_mux_core::parse_mux_apps_toml(
        r#"
[mux.apps.sample_viewer]
title = "Sample Viewer"
command = "/Applications/SampleViewer.app"
bundle_id = "com.example.sampleviewer"
folder = "Apps"
"#,
    )?;

    let mut sim_inner = SimControlServer::new_with_local_session()?;
    sim_inner.set_configured_apps(apps);
    let sim = Arc::new(Mutex::new(sim_inner));
    let _listener = spawn_sim_listener(sock_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

    let mut client = UnixControlClient::new(sock_path);
    let list_json = client.execute_ctl(ControlCommand::ListConfiguredApps)?;
    let listed = list_json
        .get("apps")
        .and_then(JsonValue::as_array)
        .ok_or("missing apps array")?;
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].get("id").and_then(JsonValue::as_str),
        Some("sample_viewer")
    );

    let launch_json = client.execute_ctl(ControlCommand::LaunchConfiguredApp {
        app_id: "sample_viewer".into(),
    })?;
    assert_eq!(
        launch_json.get("launched").and_then(JsonValue::as_bool),
        Some(true)
    );
    let session_id = launch_json
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id")?;

    let focus_json = client.execute_ctl(ControlCommand::LaunchConfiguredApp {
        app_id: "sample_viewer".into(),
    })?;
    assert_eq!(
        focus_json.get("session_id").and_then(JsonValue::as_u64),
        Some(session_id)
    );
    assert_eq!(
        focus_json.get("launched").and_then(JsonValue::as_bool),
        Some(false)
    );
    Ok(())
}

#[test]
fn adopt_and_release_app_live_socket_peer_ownership() -> TestResult {
    let tmp = ShortTempDir::new("adopt-ownership")?;
    let pty_socket = tmp.path().join("pty.sock");
    let current_pid = std::process::id();
    let s1 = SessionId::new(1);
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let s2_raw = {
        let mut guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        let created = guard.execute(ControlCommand::CreateSession {
            host_id: None,
            title: Some("Other Shell".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: None,
            activate: false,
        })?;
        created
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing s2 session_id")?
    };
    let s2 = SessionId::new(s2_raw);

    let sim_dispatch = Arc::clone(&sim);
    let _pty_listener = UnixControlListener::bind_with_heartbeat_pty_sessions_and_stage_hub(
        pty_socket.clone(),
        McpPolicy {
            deny_pty_descendants: true,
            ..McpPolicy::default()
        },
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(move || {
            Some(ActivePtyPidSnapshot {
                root_pids: HashSet::from([current_pid]),
                session_by_root_pid: HashMap::from([(current_pid, s1)]),
                helper_session_ids: std::collections::HashSet::new(),
            })
        }),
        None,
        move |cmd| {
            let mut guard = sim_dispatch
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;

    let mut pty_client = UnixControlClient::new(pty_socket);
    let hijack_adopt = pty_client.execute_ctl(ControlCommand::RegisterExternalAppSession {
        title: "Cross Session".into(),
        bundle_id: None,
        app_name: Some("Cross".into()),
        pid: Some(current_pid),
        surface: None,
        window_key: None,
        folder: None,
        adopt_session_id: Some(s2),
    });
    assert!(
        matches!(hijack_adopt, Err(ControlError::CapabilityDenied { .. })),
        "PTY peer for session 1 must not adopt session 2, got {hijack_adopt:?}"
    );

    let hijack_status = pty_client.execute_ctl(ControlCommand::SetSessionStatus {
        session_id: s2,
        status: SessionStatus::Error,
        subtitle: None,
        indicator: None,
    });
    assert!(matches!(
        hijack_status,
        Err(ControlError::CapabilityDenied { .. })
    ));

    let hijack_release =
        pty_client.execute_ctl(ControlCommand::ReleaseExternalAppSession { session_id: s2 });
    assert!(matches!(
        hijack_release,
        Err(ControlError::CapabilityDenied { .. })
    ));

    let own_adopt = pty_client.execute_ctl(ControlCommand::RegisterExternalAppSession {
        title: "Own Docked".into(),
        bundle_id: Some("com.example.own".into()),
        app_name: Some("Own Docked".into()),
        pid: Some(current_pid),
        surface: None,
        window_key: None,
        folder: None,
        adopt_session_id: Some(s1),
    })?;
    assert_eq!(
        own_adopt.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        own_adopt.get("adopted").and_then(JsonValue::as_bool),
        Some(true)
    );

    let own_status = pty_client.execute_ctl(ControlCommand::SetSessionStatus {
        session_id: s1,
        status: SessionStatus::NeedsAttention,
        subtitle: Some("Needs check".into()),
        indicator: None,
    })?;
    assert_eq!(
        own_status.get("status").and_then(JsonValue::as_str),
        Some("needs_attention")
    );

    let own_release =
        pty_client.execute_ctl(ControlCommand::ReleaseExternalAppSession { session_id: s1 })?;
    assert_eq!(
        own_release.get("released").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        own_release.get("closed").and_then(JsonValue::as_bool),
        Some(false)
    );

    let ext_socket = tmp.path().join("ext.sock");
    let sim_ext = Arc::clone(&sim);
    let _ext_listener = UnixControlListener::bind_with_heartbeat_pty_sessions_and_stage_hub(
        ext_socket.clone(),
        McpPolicy::default(),
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(|| Some(ActivePtyPidSnapshot::default())),
        None,
        move |cmd| {
            let mut guard = sim_ext
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;
    let mut ext_client = UnixControlClient::new(ext_socket);
    let ext_adopt = ext_client.execute_ctl(ControlCommand::RegisterExternalAppSession {
        title: "External Adopt".into(),
        bundle_id: None,
        app_name: Some("External Tool".into()),
        pid: Some(9001),
        surface: None,
        window_key: None,
        folder: None,
        adopt_session_id: Some(s2),
    })?;
    assert_eq!(
        ext_adopt.get("session_id").and_then(JsonValue::as_u64),
        Some(s2_raw)
    );
    assert_eq!(
        ext_adopt.get("adopted").and_then(JsonValue::as_bool),
        Some(true)
    );

    let ext_release =
        ext_client.execute_ctl(ControlCommand::ReleaseExternalAppSession { session_id: s2 })?;
    assert_eq!(
        ext_release.get("released").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        ext_release.get("closed").and_then(JsonValue::as_bool),
        Some(false)
    );
    Ok(())
}

#[test]
fn control_socket_enforces_0700_owo_and_mux_dirs_0600_socket_and_rejects_symlinks() -> TestResult {
    use owo_mux_app::control_socket::probe_control_socket_health;
    use owo_mux_core::{HealthStatus, default_app_control_socket_path};

    let home = PathBuf::from(format!("/tmp/om-m-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let canonical_sock = default_app_control_socket_path(&home);

    let owo_dir = home.join("Library/Application Support/owo");
    fs::create_dir_all(&owo_dir)?;
    fs::set_permissions(&owo_dir, fs::Permissions::from_mode(0o755))?;

    let canonical_listener =
        UnixControlListener::bind(canonical_sock.clone(), McpPolicy::default(), |_command| {
            Ok(JsonValue::String("from-canonical".into()))
        })?;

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
        fs::symlink_metadata(&canonical_sock)?.permissions().mode() & 0o777,
        0o600
    );

    let health_canonical = probe_control_socket_health(&canonical_sock);
    assert_eq!(health_canonical.status, HealthStatus::Ok);
    assert_eq!(
        health_canonical.socket_path,
        canonical_sock.display().to_string()
    );
    let mut canonical_client = UnixControlClient::new(canonical_sock.clone());
    let ctl_canonical = canonical_client.execute_ctl(ControlCommand::GetState)?;
    assert_eq!(ctl_canonical, JsonValue::String("from-canonical".into()));

    drop(canonical_listener);

    let _ = fs::remove_dir_all(&owo_dir);
    let decoy = home.join("decoy");
    fs::create_dir_all(&decoy)?;
    std::os::unix::fs::symlink(&decoy, &owo_dir)?;
    let symlink_bind =
        UnixControlListener::bind(canonical_sock.clone(), McpPolicy::default(), |_command| {
            Ok(JsonValue::Null)
        });
    assert!(matches!(
        symlink_bind,
        Err(ControlError::UnsafeSocketPath { .. })
    ));

    let _ = fs::remove_dir_all(&home);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn control_socket_peer_verification_checks_local_peertoken_and_rejects_untrusted_code_signing()
-> TestResult {
    use owo_mux_core::{
        AUDIT_TOKEN_EUID_INDEX, AUDIT_TOKEN_PID_INDEX, PeerCodeSigningIdentity,
        inspect_peer_code_signing_by_audit_token, validate_audit_token_fields,
        validate_peer_code_signing, verify_peer_credentials, verify_peer_credentials_raw_fd,
    };

    let (stream_a, _stream_b) = UnixStream::pair()?;
    verify_peer_euid(&stream_a)
        .map_err(|err| format!("expected same-UID + LOCAL_PEERTOKEN pair to pass: {err}"))?;
    let creds = verify_peer_credentials(&stream_a)?;
    assert_eq!(creds.audit_token[AUDIT_TOKEN_EUID_INDEX], creds.uid);
    assert_eq!(creds.audit_token[AUDIT_TOKEN_PID_INDEX], std::process::id());
    assert!(creds.code_signing.is_valid);

    assert!(verify_peer_credentials_raw_fd(-1).is_err());
    assert!(validate_audit_token_fields(&[0; 8], creds.uid, creds.pid).is_err());
    assert!(inspect_peer_code_signing_by_audit_token(&[0xDEAD_BEEF; 8]).is_err());

    let signed_mux = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
        team_identifier: Some("TEAMOWO123".into()),
        is_adhoc: false,
        is_valid: true,
    };
    let untrusted_peer = PeerCodeSigningIdentity {
        signing_identifier: Some("com.untrusted.caller".into()),
        team_identifier: Some("OTHER99999".into()),
        is_adhoc: false,
        is_valid: true,
    };
    assert!(validate_peer_code_signing(&signed_mux, &untrusted_peer).is_err());
    Ok(())
}

#[test]
fn control_socket_pillar5_wire_names_prompt_user_approval_staging_and_policy_file() -> TestResult {
    let tmp = ShortTempDir::new("pillar5-sock")?;
    let sock_path = tmp.path().join("control.sock");
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let sim_for_listener = Arc::clone(&sim);
    let staged_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let staged_ids_cb = Arc::clone(&staged_ids);

    let policy = McpPolicy::with_tier(owo_mux_core::McpPolicyTier::Allow, false);
    let listener = UnixControlListener::bind_with_approvals(
        sock_path.clone(),
        policy,
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(|| {
            Some(owo_mux_core::ActivePtyPidSnapshot {
                root_pids: HashSet::new(),
                session_by_root_pid: std::collections::HashMap::new(),
                helper_session_ids: std::collections::HashSet::new(),
            })
        }),
        None,
        Some(Arc::new(move |card| {
            if let Ok(mut ids) = staged_ids_cb.lock() {
                ids.push(card.id.clone());
            }
        })),
        move |cmd| {
            let mut guard = sim_for_listener
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;

    let mut stream = UnixStream::connect(&sock_path)?;
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}"#
    )?;
    stream.flush()?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let list_json = parse_json(&line)?;
    let tool_names: Vec<&str> = list_json
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .ok_or("missing tools array")?
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert!(tool_names.contains(&"owo_mux_get_state"));
    assert!(tool_names.contains(&"owo_mux_request_orchestrate"));
    assert!(tool_names.contains(&"owo_mux_get_approval"));
    assert!(tool_names.iter().all(|n| n.starts_with("owo_mux_")));

    line.clear();
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"owo_mux_send_keys","arguments":{{"session_id":1,"text":"echo hello","enter":true}}}}}}"#
    )?;
    stream.flush()?;
    reader.read_line(&mut line)?;
    let staged_json = parse_json(&line)?;
    let staged_result = staged_json
        .get("result")
        .ok_or("expected staged prompt_user_required result")?;
    assert_eq!(
        staged_result.get("status").and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    assert_eq!(
        staged_result
            .get("can_agent_self_approve")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let approval_id = staged_result
        .get("approval_id")
        .and_then(JsonValue::as_str)
        .ok_or("missing approval_id")?
        .to_string();
    assert_eq!(
        staged_ids
            .lock()
            .map_err(|_| "staged_ids lock poisoned")?
            .as_slice(),
        std::slice::from_ref(&approval_id)
    );

    line.clear();
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"owo_mux_get_approval","arguments":{{"approval_id":"{approval_id}"}}}}}}"#
    )?;
    stream.flush()?;
    reader.read_line(&mut line)?;
    let polled_json = parse_json(&line)?;
    assert_eq!(
        polled_json
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("pending")
    );

    let queue_arc = listener.approvals();
    let denied = queue_arc
        .lock()
        .map_err(|_| "approvals lock poisoned")?
        .resolve_at(
            &approval_id,
            owo_mux_core::ApprovalDecision::Deny,
            owo_mux_core::current_epoch_ms(),
        )?;
    assert!(denied.approved_action.is_none());

    line.clear();
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"owo_mux_get_approval","arguments":{{"approval_id":"{approval_id}"}}}}}}"#
    )?;
    stream.flush()?;
    reader.read_line(&mut line)?;
    let denied_json = parse_json(&line)?;
    assert_eq!(
        denied_json
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("denied")
    );

    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn control_socket_helper_pty_stages_approval_while_normal_pty_remains_blocked()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::{HashMap, HashSet};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    use owo_mux_core::{
        ActivePtyPidSnapshot, JSONRPC_CAPABILITY_DENIED, JsonValue, McpPolicy, SessionId,
        UiHeartbeat, parse_json,
    };

    let current_pid = std::process::id();
    let helper_id = SessionId::new(42);
    let helper_active = Arc::new(Mutex::new(true));
    let helper_active_provider = Arc::clone(&helper_active);
    let pty_sessions: owo_mux_app::control_socket::PtySessionPidProvider = Arc::new(move || {
        let is_helper = *helper_active_provider.lock().ok()?;
        let mut helper_session_ids = HashSet::new();
        if is_helper {
            helper_session_ids.insert(helper_id);
        }
        Some(ActivePtyPidSnapshot {
            root_pids: HashSet::from([current_pid]),
            session_by_root_pid: HashMap::from([(current_pid, helper_id)]),
            helper_session_ids,
        })
    });

    let staged_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let staged_ids_cb = Arc::clone(&staged_ids);
    let on_staged: owo_mux_app::control_socket::ApprovalStagedCallback = Arc::new(move |card| {
        if let Ok(mut guard) = staged_ids_cb.lock() {
            guard.push(card.id.clone());
        }
    });

    let tmp = ShortTempDir::new("helper-pty")?;
    let sock = tmp.path().join("control.sock");
    let _listener = UnixControlListener::bind_with_approvals(
        sock.clone(),
        McpPolicy {
            allow_orchestrate: false,
            deny_pty_descendants: true,
            ..McpPolicy::default()
        },
        Arc::new(UiHeartbeat::new_now()),
        pty_sessions,
        None,
        Some(on_staged),
        |cmd| Ok(JsonValue::String(cmd.mcp_tool_name())),
    )?;

    // 1. As the verified OwO Helper PTY, create_session stages a Pillar 5 Micro-Approval Card.
    let mut stream = UnixStream::connect(&sock)?;
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"owo_mux_create_session","arguments":{{"title":"agent-1"}}}}}}"#
    )?;
    stream.flush()?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let helper_resp = parse_json(&line)?;
    assert_eq!(
        helper_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );
    assert_eq!(staged_ids.lock().map_err(|_| "poisoned")?.len(), 1);

    // 2. As the verified OwO Helper PTY, UnixControlClient::probe_server_stages_orchestrate()
    //    returns true so `owo-mux mcp` stdio advertises orchestrate tools and stages approvals.
    let helper_client = UnixControlClient::new(sock.clone());
    assert!(
        helper_client.probe_server_stages_orchestrate(),
        "Helper PTY MCP stdio probe must detect orchestrate staging support"
    );

    // 3. As the verified OwO Helper PTY, customize-tier rename_session executes directly.
    line.clear();
    writeln!(
        stream,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"owo_mux_rename_session","arguments":{{"session_id":1,"title":"Worker 1"}}}}}}"#
    )?;
    stream.flush()?;
    reader.read_line(&mut line)?;
    let rename_resp = parse_json(&line)?;
    assert_eq!(
        rename_resp.get("result").and_then(JsonValue::as_str),
        Some("owo_mux_rename_session")
    );
    drop(stream);

    // 4. Once the same PID belongs to a normal (non-helper) PTY, probe returns false and create_session fails closed.
    *helper_active.lock().map_err(|_| "poisoned")? = false;
    assert!(
        !helper_client.probe_server_stages_orchestrate(),
        "normal PTY MCP stdio probe must stay fail-closed"
    );
    let mut normal_stream = UnixStream::connect(&sock)?;
    writeln!(
        normal_stream,
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"owo_mux_create_session","arguments":{{"title":"rogue"}}}}}}"#
    )?;
    normal_stream.flush()?;
    let mut normal_reader = BufReader::new(normal_stream);
    line.clear();
    normal_reader.read_line(&mut line)?;
    let normal_resp = parse_json(&line)?;
    assert_eq!(
        normal_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn inside_pty_peer_can_register_update_and_release_secondary_window_key_session()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_app::macos_window::StageRectHub;
    use owo_mux_core::{ExternalAppTarget, SessionStatus, SimControlServer};

    let tmp = ShortTempDir::new("window-key-pty")?;
    let pty_socket = tmp.path().join("pty.sock");

    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let s1 = SessionId::new(1);
    let s2 = {
        let mut guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        let created = guard.execute(ControlCommand::CreateSession {
            host_id: None,
            title: Some("Sibling".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
            agent_profile: None,
            folder_id: None,
            activate: false,
        })?;
        SessionId::new(
            created
                .get("session_id")
                .and_then(JsonValue::as_u64)
                .ok_or("missing session_id")?,
        )
    };

    let current_pid = std::process::id();
    let stage_hub = Arc::new(StageRectHub::new(current_pid));
    let sync_hub = |sim: &Arc<Mutex<SimControlServer>>, hub: &Arc<StageRectHub>| {
        if let Ok(guard) = sim.lock() {
            let controller = guard.runtime().controller();
            hub.update_sessions(
                controller.active_session_id(),
                controller
                    .sessions()
                    .iter()
                    .map(|session| (session.id, session.external_app.clone())),
            );
        }
    };
    sync_hub(&sim, &stage_hub);

    let sim_dispatch = Arc::clone(&sim);
    let hub_dispatch = Arc::clone(&stage_hub);
    let _pty_listener = UnixControlListener::bind_with_heartbeat_pty_sessions_and_stage_hub(
        pty_socket.clone(),
        McpPolicy {
            deny_pty_descendants: true,
            ..McpPolicy::default()
        },
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(move || {
            Some(ActivePtyPidSnapshot {
                root_pids: HashSet::from([current_pid]),
                session_by_root_pid: HashMap::from([(current_pid, s1)]),
                helper_session_ids: HashSet::new(),
            })
        }),
        Some(Arc::clone(&stage_hub)),
        move |cmd| {
            let result = {
                let mut guard = sim_dispatch
                    .lock()
                    .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
                guard.execute(cmd)
            };
            if result.is_ok() {
                sync_hub(&sim_dispatch, &hub_dispatch);
            }
            result
        },
    )?;

    let mut pty_client = UnixControlClient::new(pty_socket);

    // Register secondary window with same PID and window_key.
    let secondary = pty_client.execute_ctl(ControlCommand::RegisterExternalAppSession {
        title: "consts-Models".into(),
        bundle_id: Some("net.runelite.launcher".into()),
        app_name: Some("RuneLite".into()),
        pid: Some(current_pid),
        surface: None,
        window_key: Some("consts-models:1".into()),
        folder: None,
        adopt_session_id: None,
    })?;
    let secondary_id = SessionId::new(
        secondary
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing secondary session_id")?,
    );
    assert_ne!(secondary_id, s1);
    assert_eq!(
        stage_hub.external_app_target(secondary_id),
        Some(
            ExternalAppTarget::new(
                Some("net.runelite.launcher".into()),
                Some("RuneLite".into()),
                Some(current_pid),
                None,
            )?
            .with_window_key(Some("consts-models:1".into()))?
        )
    );

    // InsidePty peer can update status and release its own secondary window_key session.
    let status = pty_client.execute_ctl(ControlCommand::SetSessionStatus {
        session_id: secondary_id,
        status: SessionStatus::NeedsAttention,
        subtitle: Some("3D viewer".into()),
        indicator: None,
    })?;
    assert_eq!(
        status.get("status").and_then(JsonValue::as_str),
        Some("needs_attention")
    );

    let released = pty_client.execute_ctl(ControlCommand::ReleaseExternalAppSession {
        session_id: secondary_id,
    })?;
    assert_eq!(released.get("released").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(released.get("closed").and_then(JsonValue::as_bool), Some(true));

    // Sibling session s2 remains protected from InsidePty release.
    let hijack = pty_client.execute_ctl(ControlCommand::ReleaseExternalAppSession {
        session_id: s2,
    });
    assert!(matches!(hijack, Err(ControlError::CapabilityDenied { .. })));

    Ok(())
}

#[test]
fn default_open_control_socket_hot_reload_and_concurrent_policy_fuzz() -> TestResult {
    use std::sync::RwLock;
    use owo_mux_app::config_watcher::ConfigDirWatcher;
    use owo_mux_app::owod_client::EchoSuppressor;
    use owo_mux_core::{
        MCP_POLICY_FILENAME, McpPolicyLoadOutcome, McpPolicyTier, load_mcp_policy_from_path,
        verify_peer_uid_raw_fd,
    };

    assert!(verify_peer_uid_raw_fd(-1).is_err());

    let tmp = ShortTempDir::new("hot-reload")?;
    let config_dir = tmp.path().join("owo-cfg");
    fs::create_dir_all(&config_dir)?;
    let policy_path = config_dir.join(MCP_POLICY_FILENAME);
    let sock_path = tmp.path().join("control.sock");

    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let shared_policy = Arc::new(RwLock::new(McpPolicy::default()));
    let self_pid = std::process::id();
    let pty_sessions: owo_mux_app::control_socket::PtySessionPidProvider = Arc::new(move || {
        Some(ActivePtyPidSnapshot {
            root_pids: HashSet::from([self_pid]),
            session_by_root_pid: HashMap::from([(self_pid, SessionId::new(1))]),
            helper_session_ids: HashSet::new(),
        })
    });

    let sim_dispatch = Arc::clone(&sim);
    let _listener = UnixControlListener::bind_with_shared_policy(
        sock_path.clone(),
        Arc::clone(&shared_policy),
        Arc::new(UiHeartbeat::new_now()),
        pty_sessions,
        None,
        None,
        Arc::new(Mutex::new(EchoSuppressor::new())),
        None,
        None,
        move |cmd| {
            let mut guard = sim_dispatch
                .lock()
                .map_err(|_| ControlError::ExecutionFailed("sim lock poisoned".into()))?;
            guard.execute(cmd)
        },
    )?;

    let watcher_policy = Arc::clone(&shared_policy);
    let watcher_path = policy_path.clone();
    let _watcher = ConfigDirWatcher::spawn(
        config_dir.clone(),
        Arc::new(Mutex::new(EchoSuppressor::new())),
        Arc::new(move |event| {
            if event.file == MCP_POLICY_FILENAME {
                let outcome = load_mcp_policy_from_path(&watcher_path);
                let next = McpPolicy::from_policy_file(&outcome, None, None);
                if let Ok(mut guard) = watcher_policy.write() {
                    *guard = next;
                }
            }
        }),
    )?;

    let send_raw = |line: &str| -> Result<JsonValue, Box<dyn std::error::Error>> {
        let mut stream = UnixStream::connect(&sock_path)?;
        writeln!(stream, "{line}")?;
        stream.flush()?;
        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader.read_line(&mut resp)?;
        Ok(parse_json(resp.trim())?)
    };

    let wait_policy = |pred: &dyn Fn(McpPolicy) -> bool| -> Result<(), Box<dyn std::error::Error>> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(guard) = shared_policy.read()
                && pred(*guard)
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(format!("timed out waiting for policy reload: {:?}", shared_policy.read()).into())
    };

    let create_req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"owo_mux_create_session","arguments":{"title":"default-open"}}}"#;
    let open_resp = send_raw(create_req)?;
    assert!(
        open_resp.get("result").is_some(),
        "default-open InsidePty tools/call create_session must succeed, got {open_resp:?}"
    );

    let write_policy = |body: &str, mode: u32| -> Result<(), Box<dyn std::error::Error>> {
        let tmp_file = config_dir.join(".mcp-policy.tmp");
        fs::write(&tmp_file, body)?;
        fs::set_permissions(&tmp_file, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp_file, &policy_path)?;
        Ok(())
    };

    write_policy(
        "schema_version = 1\ndefault_action = \"prompt-user\"\n[services.mux]\nmode = \"prompt-user\"\n",
        0o600,
    )?;
    wait_policy(&|p| p.tier == McpPolicyTier::PromptUser)?;
    let prompt_resp = send_raw(create_req)?;
    assert_eq!(
        prompt_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("prompt_user_required")
    );

    write_policy(
        "schema_version = 1\ndefault_action = \"read-only\"\n[services.mux]\nmode = \"read-only\"\n",
        0o600,
    )?;
    wait_policy(&|p| p.tier == McpPolicyTier::ReadOnly)?;
    let ro_resp = send_raw(create_req)?;
    assert_eq!(
        ro_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    write_policy(
        "schema_version = 1\ndefault_action = \"allow\"\n[services.mux]\nmode = \"allow\"\ndeny_pty_descendants = true\n",
        0o600,
    )?;
    wait_policy(&|p| p.tier == McpPolicyTier::Allow && p.deny_pty_descendants)?;
    let pty_denied_resp = send_raw(create_req)?;
    assert_eq!(
        pty_denied_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    write_policy("not valid toml", 0o600)?;
    wait_policy(&|p| p.tier == McpPolicyTier::Off)?;
    let off_resp = send_raw(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"owo_mux_get_state","arguments":{}}}"#,
    )?;
    assert_eq!(
        off_resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );

    write_policy(
        "schema_version = 1\ndefault_action = \"allow\"\n[services.mux]\nmode = \"allow\"\n",
        0o600,
    )?;
    wait_policy(&|p| p.tier == McpPolicyTier::Allow && p.allow_orchestrate)?;
    fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o644))?;
    wait_policy(&|p| p.tier == McpPolicyTier::Off)?;
    fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600))?;
    wait_policy(&|p| p.tier == McpPolicyTier::Allow && p.allow_orchestrate)?;

    let decoy_policy = tmp.path().join("decoy-policy.toml");
    fs::write(
        &decoy_policy,
        "schema_version = 1\ndefault_action = \"allow\"\n[services.mux]\nmode = \"allow\"\n",
    )?;
    fs::set_permissions(&decoy_policy, fs::Permissions::from_mode(0o600))?;
    fs::remove_file(&policy_path)?;
    std::os::unix::fs::symlink(&decoy_policy, &policy_path)?;
    wait_policy(&|p| p.tier == McpPolicyTier::Off)?;

    fs::remove_file(&policy_path)?;
    wait_policy(&|p| p.tier == McpPolicyTier::Allow && p.allow_orchestrate && !p.deny_pty_descendants)?;
    let recovered = send_raw(create_req)?;
    assert!(recovered.get("result").is_some());

    let flipper_policy = Arc::clone(&shared_policy);
    let stop_flip = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flip_clone = Arc::clone(&stop_flip);
    let flipper = thread::spawn(move || {
        let states = [
            McpPolicy::default(),
            McpPolicy::with_tier(McpPolicyTier::ReadOnly, false),
            McpPolicy::with_tier(McpPolicyTier::Off, false),
            McpPolicy::from_policy_file(&McpPolicyLoadOutcome::Missing, Some(false), None),
        ];
        let mut i = 0usize;
        while !stop_flip_clone.load(Ordering::Relaxed) {
            if let Ok(mut guard) = flipper_policy.write() {
                *guard = states[i % states.len()];
            }
            i = i.wrapping_add(1);
            thread::sleep(Duration::from_millis(2));
        }
    });

    let mut workers = Vec::new();
    for worker_idx in 0..4 {
        let path = sock_path.clone();
        workers.push(thread::spawn(move || -> Result<(), String> {
            for iter in 0..10 {
                let mut stream = UnixStream::connect(&path).map_err(|e| e.to_string())?;
                let req = if (worker_idx + iter) % 2 == 0 {
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"owo_mux_get_state","arguments":{}}}"#
                } else {
                    r#"{"jsonrpc":"2.0","id":1,"method":"ctl/call","params":{"name":"get_state","arguments":{}}}"#
                };
                writeln!(stream, "{req}").map_err(|e| e.to_string())?;
                stream.flush().map_err(|e| e.to_string())?;
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).map_err(|e| e.to_string())?;
                let parsed = parse_json(line.trim()).map_err(|e| e.to_string())?;
                if parsed.get("result").is_none() && parsed.get("error").is_none() {
                    return Err(format!("invalid JSON-RPC response: {parsed:?}"));
                }
            }
            Ok(())
        }));
    }
    for worker in workers {
        worker.join().map_err(|_| "worker panicked")??;
    }
    stop_flip.store(true, Ordering::Relaxed);
    let _ = flipper.join();

    Ok(())
}
