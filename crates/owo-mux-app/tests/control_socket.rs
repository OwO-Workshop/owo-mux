use std::collections::{BTreeMap, HashSet};
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

fn spawn_command_guarded(
    cmd: &mut Command,
) -> Result<std::process::Child, Box<dyn std::error::Error>> {
    let _read_guard = STALE_SOCKET_SPAWN_GUARD
        .read()
        .map_err(|_| "stale socket guard poisoned")?;
    Ok(cmd.spawn()?)
}

use owo_mux_app::LocalPtySessionBackend;
use owo_mux_app::control_socket::{
    CliCommand, CliError, UnixControlClient, UnixControlListener, cli_usage_text, parse_cli_args,
    probe_control_socket_health, probe_control_socket_health_with_timeout, verify_peer_euid,
};
use owo_mux_core::{
    AmbientPreset, AttentionColorUpdate, ControlCommand, ControlError, ControlServer,
    CycleDirection, DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS, DefaultSidebarMode, FocusTarget,
    HealthStatus, Host, HostConnectionStatus, HostId, IconPackId, JSONRPC_CAPABILITY_DENIED,
    JSONRPC_PARSE_ERROR, JsonValue, LayoutPreset, McpPolicy, NotificationSettingsUpdate, PanelSlot,
    PopoverAction, PowerEnvironment, PowerSource, RepoSlug, RightDrawerTab, ScreenshotWindow,
    SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig, SessionStatus, SettingsTab,
    SidebarMode, SimControlServer, StatusBarSettingsUpdate, TerminalClipboardWritePolicy,
    TerminalCursorStyle, TerminalPalettePreset, TerminalSettingsUpdate, TerminalSize,
    ThemeOverrides, ThemePreset, TicketFilter, TicketId, TicketRecord, TicketState, UiHeartbeat,
    UiNavigationTarget, current_epoch_ms, handle_control_socket_line, parse_json,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SAMPLE_MINIMAL_WASM: &[u8] = &[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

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

fn sample_ticket(number: u64, title: &str) -> Result<TicketRecord, Box<dyn std::error::Error>> {
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    Ok(TicketRecord {
        id: repo.ticket_id(number),
        repository: repo,
        number,
        title: title.into(),
        url: format!("https://github.com/owo-workshop/owo-mux/issues/{number}"),
        body: "Part of #10".into(),
        labels: vec!["ready-for-agent".into()],
        assignees: Vec::new(),
        is_open: true,
        parent_number: Some(10),
        sub_issue_total: 0,
        sub_issue_completed: 0,
        open_blocker_count: 0,
        blocked_by_numbers: Vec::new(),
        updated_at: None,
        author: None,
        comment_count: 0,
    })
}

fn run_mcp_cli_session(
    args: &[&str],
    requests: &[&str],
) -> Result<Vec<JsonValue>, Box<dyn std::error::Error>> {
    run_mcp_cli_session_with_env(args, requests, &[])
}

fn run_mcp_cli_session_with_env(
    args: &[&str],
    requests: &[&str],
    envs: &[(&str, &str)],
) -> Result<Vec<JsonValue>, Box<dyn std::error::Error>> {
    let bin = env!("CARGO_BIN_EXE_owo-mux");
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let mut child = spawn_command_guarded(&mut cmd)?;

    {
        let mut stdin = child.stdin.take().ok_or("missing child stdin")?;
        for line in requests {
            writeln!(stdin, "{line}")?;
        }
        stdin.flush()?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("owo-mux mcp exited with {:?}: {stderr}", output.status).into());
    }

    let stdout = String::from_utf8(output.stdout)?;
    let mut parsed = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            parsed.push(parse_json(trimmed)?);
        }
    }
    Ok(parsed)
}

#[test]
fn cli_argument_parser_handles_macos_psn_flags_and_typed_errors() -> TestResult {
    assert_eq!(
        parse_cli_args(["owo-mux".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "-psn_0_123456".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "--allow-orchestrate".into(),
            "--socket=/tmp/cb.sock".into(),
        ])?,
        CliCommand::LaunchApp {
            allow_orchestrate: true,
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "mcp".into(),
            "--allow-orchestrate".into(),
            "--socket".into(),
            "/tmp/cb.sock".into(),
            "--config".into(),
            "/tmp/cfg.toml".into(),
        ])?,
        CliCommand::Mcp {
            allow_orchestrate: true,
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
            config_path: Some(PathBuf::from("/tmp/cfg.toml")),
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--help".into()])?,
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "--bogus".into()]),
        Err(CliError::UnknownArgument {
            command: "owo-mux",
            argument: "--bogus".into(),
        })
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "mcp".into(), "--bogus".into()]),
        Err(CliError::UnknownArgument {
            command: "owo-mux mcp",
            argument: "--bogus".into(),
        })
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "mcp".into(),
            "--socket".into(),
            "--allow-orchestrate".into(),
        ]),
        Err(CliError::MissingValue("--socket"))
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "health".into()])?,
        CliCommand::Health { socket_path: None }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "health".into(),
            "--socket".into(),
            "/tmp/cb.sock".into(),
        ])?,
        CliCommand::Health {
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "health".into(),
            "--socket=/tmp/cb.sock".into()
        ])?,
        CliCommand::Health {
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "health".into(), "--help".into()])?,
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "health".into(), "--socket".into()]),
        Err(CliError::MissingValue("--socket"))
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "health".into(),
            "--allow-orchestrate".into(),
        ]),
        Err(CliError::UnknownArgument {
            command: "owo-mux health",
            argument: "--allow-orchestrate".into(),
        })
    );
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
    let _listener =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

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
fn owo_mux_mcp_stdio_binary_enforces_two_tier_boundary_and_opt_in_paths() -> TestResult {
    let dir = ShortTempDir::new("stdio")?;
    let socket_path = dir.path().join("control.sock");
    let default_config = dir.path().join("default-config.toml");
    fs::write(&default_config, "")?;

    let html_file = dir.path().join("preview.html");
    fs::write(&html_file, "<!doctype html><h1>Artifact</h1>")?;
    let wasm_dir = dir.path().join("wasm-panel");
    fs::create_dir_all(&wasm_dir)?;
    fs::write(
        wasm_dir.join("index.html"),
        "<!doctype html><body>WASM</body>",
    )?;
    fs::write(wasm_dir.join("mod.wasm"), SAMPLE_MINIMAL_WASM)?;

    let mut sim_inner = SimControlServer::new_with_local_session()?;
    sim_inner.set_tickets(vec![
        sample_ticket(18, "MCP server")?,
        sample_ticket(19, "Follow-up ticket")?,
    ]);
    let sim = Arc::new(Mutex::new(sim_inner));

    let missing_cfg = dir.path().join("does-not-exist.toml");
    let mut bad_cfg_cmd = Command::new(env!("CARGO_BIN_EXE_owo-mux"));
    bad_cfg_cmd
        .args(["mcp", "--config", &missing_cfg.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let bad_cfg_out = spawn_command_guarded(&mut bad_cfg_cmd)?.wait_with_output()?;
    assert!(!bad_cfg_out.status.success());

    {
        let _listener =
            spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

        let open_html_req = {
            let mut args = BTreeMap::new();
            args.insert(
                "target".into(),
                JsonValue::String(html_file.to_string_lossy().into_owned()),
            );
            args.insert("title".into(), JsonValue::String("Custom Report".into()));
            let mut params = BTreeMap::new();
            params.insert("name".into(), JsonValue::String("open_artifact".into()));
            params.insert("arguments".into(), JsonValue::Object(args));
            let mut req = BTreeMap::new();
            req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
            req.insert("id".into(), JsonValue::Integer(4));
            req.insert("method".into(), JsonValue::String("tools/call".into()));
            req.insert("params".into(), JsonValue::Object(params));
            JsonValue::Object(req).to_json_string()
        };

        let register_wasm_req = {
            let mut args = BTreeMap::new();
            args.insert("id".into(), JsonValue::String("live-viz".into()));
            args.insert(
                "path".into(),
                JsonValue::String(wasm_dir.to_string_lossy().into_owned()),
            );
            let mut params = BTreeMap::new();
            params.insert(
                "name".into(),
                JsonValue::String("register_wasm_panel".into()),
            );
            params.insert("arguments".into(), JsonValue::Object(args));
            let mut req = BTreeMap::new();
            req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
            req.insert("id".into(), JsonValue::Integer(5));
            req.insert("method".into(), JsonValue::String("tools/call".into()));
            req.insert("params".into(), JsonValue::Object(params));
            JsonValue::Object(req).to_json_string()
        };

        let sock_str = socket_path.to_string_lossy().into_owned();
        let cfg_str = default_config.to_string_lossy().into_owned();
        let responses = run_mcp_cli_session(
            &["mcp", "--socket", &sock_str, "--config", &cfg_str],
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
                &open_html_req,
                &register_wasm_req,
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"set_theme","arguments":{"preset":"gruvbox"}}}"#,
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"set_buddy_note","arguments":{"session_id":1,"note":"MCP live"}}}"#,
                r#"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{"name":"set_buddy_species","arguments":{"session_id":1,"species":"clack"}}}"#,
                r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_tickets","arguments":{}}}"#,
                r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"send_keys","arguments":{"session_id":1,"text":"blocked","enter":true}}}"#,
                r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"create_session","arguments":{"title":"blocked"}}}"#,
                r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"dispatch_ticket","arguments":{"ticket_id":"owo-workshop/owo-mux#18"}}}"#,
                "{not valid json",
                r#"{"jsonrpc":"2.0","id":12,"method":"ping"}"#,
            ],
        )?;

        assert_eq!(responses.len(), 14);
        assert_eq!(
            responses[2]
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(51)
        );
        assert_eq!(
            responses[3]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            responses[4]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            responses[7]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        for idx in [9usize, 10, 11] {
            assert_eq!(
                responses[idx]
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(JsonValue::as_i64),
                Some(JSONRPC_CAPABILITY_DENIED),
                "expected capability denied for response[{idx}]: {}",
                responses[idx].to_json_string()
            );
        }
        assert_eq!(
            responses[12]
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_PARSE_ERROR)
        );
        assert!(responses[13].get("result").is_some());

        let mismatch = run_mcp_cli_session(
            &[
                "mcp",
                "--allow-orchestrate",
                "--socket",
                &sock_str,
                "--config",
                &cfg_str,
            ],
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_keys","arguments":{"session_id":1,"text":"blocked","enter":true}}}"#,
            ],
        )?;
        assert_eq!(
            mismatch[0]
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_CAPABILITY_DENIED)
        );
    }

    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        assert!(
            guard
                .runtime()
                .controller()
                .is_panel_visible(PanelSlot::Artifact)
        );
        assert_eq!(guard.runtime().controller().sessions().len(), 1);
    }

    {
        let _listener = spawn_sim_listener(
            socket_path.clone(),
            McpPolicy::with_orchestrate(true),
            Arc::clone(&sim),
        )?;
        let sock_str = socket_path.to_string_lossy().into_owned();
        let cfg_str = default_config.to_string_lossy().into_owned();
        let responses = run_mcp_cli_session(
            &[
                "mcp",
                "--allow-orchestrate",
                "--socket",
                &sock_str,
                "--config",
                &cfg_str,
            ],
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"dispatch_ticket","arguments":{"ticket_id":"owo-workshop/owo-mux#18","host_id":"local","agent":"claude"}}}"#,
            ],
        )?;
        assert_eq!(
            responses[0]
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(67)
        );
        assert_eq!(
            responses[1]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    {
        let _listener = spawn_sim_listener(
            socket_path.clone(),
            McpPolicy::with_orchestrate(true),
            Arc::clone(&sim),
        )?;
        let config_path = dir.path().join("opt-in-config.toml");
        fs::write(
            &config_path,
            format!(
                "[mcp]\nallow_orchestrate = true\nsocket_path = \"{}\"\n",
                socket_path.display()
            ),
        )?;
        let cfg_str = config_path.to_string_lossy().into_owned();
        let responses = run_mcp_cli_session(
            &["mcp", "--config", &cfg_str],
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_session","arguments":{"title":"opted-in-worker"}}}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"send_keys","arguments":{"session_id":3,"text":"cargo check","enter":true}}}"#,
            ],
        )?;
        assert_eq!(
            responses[0]
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(67)
        );
        assert_eq!(
            responses[1]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            responses[2]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
    assert_eq!(guard.runtime().controller().sessions().len(), 3);
    assert_eq!(
        guard
            .runtime()
            .session_backend()
            .written_input(SessionId::new(3)),
        Some(&b"cargo check\r"[..])
    );
    Ok(())
}

fn run_health_cli_command(
    args: &[&str],
    clear_home: bool,
) -> Result<(Option<i32>, JsonValue), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_owo-mux"));
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if clear_home {
        cmd.env_remove("HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("OWO_CONFIG_DIR");
    }
    let output = spawn_command_guarded(&mut cmd)?.wait_with_output()?;
    let stdout = String::from_utf8(output.stdout)?;
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "owo-mux health must emit JSON on stdout (stderr: {})",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.code(), parse_json(trimmed)?))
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

    let (ok_code, ok_json) = run_health_cli_command(&["health", "--socket", &sock_str], false)?;
    assert!(
        !dispatcher_exited.load(Ordering::SeqCst),
        "dispatcher must still be wedged when CLI health returns"
    );
    assert_eq!(ok_code, Some(0));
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
    let (stalled_code, stalled_json) =
        run_health_cli_command(&["health", "--socket", &sock_str], false)?;
    assert_eq!(stalled_code, Some(1));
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
fn health_cli_reports_not_running_disabled_timeout_and_unsafe_socket_without_hanging() -> TestResult
{
    let dir = ShortTempDir::new("health-states")?;

    let missing_sock = dir.path().join("missing.sock");
    let missing_str = missing_sock.to_string_lossy().into_owned();
    let (missing_code, missing_json) =
        run_health_cli_command(&["health", "--socket", &missing_str], false)?;
    assert_eq!(missing_code, Some(1));
    assert_eq!(
        missing_json.get("status").and_then(JsonValue::as_str),
        Some("not_running")
    );

    let stale_sock = dir.path().join("stale.sock");
    create_stale_socket(&stale_sock)?;
    let stale_str = stale_sock.to_string_lossy().into_owned();
    let (stale_code, stale_json) =
        run_health_cli_command(&["health", "--socket", &stale_str], false)?;
    assert_eq!(stale_code, Some(1));
    assert_eq!(
        stale_json.get("status").and_then(JsonValue::as_str),
        Some("not_running")
    );

    let (unconfigured_code, unconfigured_json) = run_health_cli_command(&["health"], true)?;
    assert_eq!(unconfigured_code, Some(1));
    assert_eq!(
        unconfigured_json.get("status").and_then(JsonValue::as_str),
        Some("disabled")
    );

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
    let legacy_str = legacy_sock.to_string_lossy().into_owned();
    let (legacy_code, legacy_json) =
        run_health_cli_command(&["health", "--socket", &legacy_str], false)?;
    assert_eq!(legacy_code, Some(1));
    assert_eq!(
        legacy_json.get("status").and_then(JsonValue::as_str),
        Some("disabled")
    );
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
    let symlink_str = symlink_sock.to_string_lossy().into_owned();
    let (unsafe_code, unsafe_json) =
        run_health_cli_command(&["health", "--socket", &symlink_str], false)?;
    assert_eq!(unsafe_code, Some(1));
    assert_eq!(
        unsafe_json.get("status").and_then(JsonValue::as_str),
        Some("error")
    );
    Ok(())
}

fn run_ctl_cli_command(
    args: &[&str],
) -> Result<(Option<i32>, JsonValue), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_owo-mux"));
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = spawn_command_guarded(&mut cmd)?.wait_with_output()?;
    let stdout = String::from_utf8(output.stdout)?;
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "owo-mux ctl must emit JSON on stdout (stderr: {})",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.code(), parse_json(trimmed)?))
}

#[test]
fn ctl_cli_argument_parser_covers_all_subcommands_dash_prefixed_values_and_errors() -> TestResult {
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "activate".into()])?,
        CliCommand::Ctl {
            command: ControlCommand::Activate,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "--socket".into(),
            "/tmp/cb.sock".into(),
            "quit".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::Quit,
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "list".into(),
            "--host".into(),
            "devbox".into(),
            "--status".into(),
            "running".into(),
            "--socket=/tmp/cb.sock".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListSessions {
                host_id: Some(HostId::new("devbox")),
                status: Some(SessionStatus::Running),
            },
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "session-3".into(),
            "--no-activate".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::FocusSession {
                target: FocusTarget::SessionId(SessionId::new(3)),
                activate: false,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "--index".into(),
            "2".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::FocusSession {
                target: FocusTarget::Index(2),
                activate: true,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "cycle".into(),
            "next".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CycleSession {
                direction: CycleDirection::Next,
                activate: true,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "cycle".into(),
            "prev".into(),
            "--no-activate".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CycleSession {
                direction: CycleDirection::Prev,
                activate: false,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "next-attention".into(),
            "--no-activate".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::FocusNextAttention { activate: false },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "create".into(),
            "--host".into(),
            "devbox".into(),
            "--cwd".into(),
            "/workspace".into(),
            "--program".into(),
            "/bin/zsh".into(),
            "--arg".into(),
            "-lic".into(),
            "--arg".into(),
            "agy --dangerously-skip-permissions; exec zsh -l".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CreateSession {
                host_id: Some(HostId::new("devbox")),
                title: None,
                working_directory: Some("/workspace".into()),
                program: Some("/bin/zsh".into()),
                args: vec![
                    "-lic".into(),
                    "agy --dangerously-skip-permissions; exec zsh -l".into(),
                ],
                activate: true,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "close".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CloseSession { session_id: None },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "close".into(),
            "2".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CloseSession {
                session_id: Some(SessionId::new(2)),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--session".into(),
            "2".into(),
            "--text".into(),
            "-v".into(),
            "--paste".into(),
            "--key".into(),
            "ctrl-c".into(),
            "--key=escape".into(),
            "--enter".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SendKeys {
                session_id: Some(SessionId::new(2)),
                text: "-v".into(),
                keys: vec!["ctrl-c".into(), "escape".into()],
                enter: true,
                bracketed_paste: true,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "read".into(),
            "--session".into(),
            "session-2".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ReadTerminal {
                session_id: Some(SessionId::new(2)),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "--help".into()])?,
        CliCommand::Help
    );

    assert!(matches!(
        parse_cli_args(["owo-mux".into(), "ctl".into()]),
        Err(CliError::MissingSubcommand("owo-mux ctl"))
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "1".into(),
            "--index".into(),
            "1".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "--index".into(),
            "0".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "send".into()]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--key".into(),
            "bogus-key".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "--index".into(),
            "-1".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--index",
            ..
        })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "--index=-1".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--index",
            ..
        })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "sessions".into(),
            "focus".into(),
            "--index".into(),
            "9223372036854775808".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--index",
            ..
        })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--session".into(),
            "+1".into(),
            "--enter".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--session",
            ..
        })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--text".into(),
            "first".into(),
            "--text".into(),
            "second".into(),
        ]),
        Err(CliError::InvalidValue { flag: "--text", .. })
    ));
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--text".into(),
            "x".repeat(owo_mux_core::MAX_SEND_KEYS_BYTES),
        ])
        .is_ok()
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--text".into(),
            "x".repeat(owo_mux_core::MAX_SEND_KEYS_BYTES + 1),
        ]),
        Err(CliError::InvalidValue { flag: "--text", .. })
    ));
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "send".into(),
            "--text".into(),
            "--help".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SendKeys {
                session_id: None,
                text: "--help".into(),
                keys: Vec::new(),
                enter: false,
                bracketed_paste: false,
            },
            socket_path: None,
        }
    );

    let usage = cli_usage_text();
    for required_fragment in [
        "owo-mux ctl activate",
        "owo-mux ctl quit",
        "owo-mux ctl sessions list",
        "owo-mux ctl sessions focus",
        "owo-mux ctl sessions cycle",
        "owo-mux ctl sessions next-attention",
        "owo-mux ctl sessions create",
        "owo-mux ctl sessions close",
        "owo-mux ctl send",
        "owo-mux ctl read",
    ] {
        assert!(
            usage.contains(required_fragment),
            "usage missing `{required_fragment}`"
        );
    }
    Ok(())
}

#[test]
fn ctl_cli_binary_executes_every_command_over_0600_socket_while_mcp_stays_fail_closed() -> TestResult
{
    let dir = ShortTempDir::new("ctl-e2e")?;
    let socket_path = dir.path().join("control.sock");
    let sock_str = socket_path.to_string_lossy().into_owned();
    let default_config = dir.path().join("empty.toml");
    fs::write(&default_config, "")?;
    let cfg_str = default_config.to_string_lossy().into_owned();

    let mut sim_inner = SimControlServer::new_with_local_session()?;
    sim_inner.runtime_mut().register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    let sim = Arc::new(Mutex::new(sim_inner));

    let _listener =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

    let (act_code, act_json) = run_ctl_cli_command(&["ctl", "--socket", &sock_str, "activate"])?;
    assert_eq!(act_code, Some(0));
    assert_eq!(
        act_json.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (create_code, create_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "create",
        "--socket",
        &sock_str,
        "--host",
        "devbox",
        "--cwd",
        "/workspace",
        "--program",
        "/bin/zsh",
        "--arg",
        "-lic",
        "--arg",
        "agy --dangerously-skip-permissions; exec zsh -l",
    ])?;
    assert_eq!(create_code, Some(0));
    assert_eq!(
        create_json.get("session_id").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        create_json.get("host_id").and_then(JsonValue::as_str),
        Some("devbox")
    );
    assert_eq!(
        create_json.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );
    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        let spawned = guard
            .runtime()
            .session_backend()
            .spawn_config(SessionId::new(2))
            .ok_or("missing spawn config for session 2")?;
        assert_eq!(spawned.program.as_deref(), Some("/bin/zsh"));
        assert_eq!(
            spawned.args,
            vec![
                "-lic".to_string(),
                "agy --dangerously-skip-permissions; exec zsh -l".to_string()
            ]
        );
    }

    let (list_code, list_json) =
        run_ctl_cli_command(&["ctl", "sessions", "list", "--socket", &sock_str])?;
    assert_eq!(list_code, Some(0));
    assert_eq!(
        list_json
            .get("sessions")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );

    let (cycle_code, cycle_json) =
        run_ctl_cli_command(&["ctl", "sessions", "cycle", "next", "--socket", &sock_str])?;
    assert_eq!(cycle_code, Some(0));
    assert_eq!(
        cycle_json
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        cycle_json.get("activated").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (focus_idx_code, focus_idx_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "focus",
        "--index",
        "2",
        "--no-activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(focus_idx_code, Some(0));
    assert_eq!(
        focus_idx_json
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        focus_idx_json.get("activated").and_then(JsonValue::as_bool),
        Some(false)
    );

    {
        let mut guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        guard
            .runtime_mut()
            .session_backend_mut()
            .push_output(SessionId::new(1), b"agent waiting\x07".to_vec())?;
        guard.runtime_mut().pump_events_at(200)?;
    }
    let (attn_code, attn_json) =
        run_ctl_cli_command(&["ctl", "sessions", "next-attention", "--socket", &sock_str])?;
    assert_eq!(attn_code, Some(0));
    assert_eq!(
        attn_json.get("focused").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        attn_json
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(1)
    );

    let (send_code, send_json) = run_ctl_cli_command(&[
        "ctl",
        "send",
        "--socket",
        &sock_str,
        "--text",
        "cargo test",
        "--key",
        "ctrl-c",
        "--key",
        "escape",
        "--key",
        "tab",
        "--key",
        "up",
        "--enter",
    ])?;
    assert_eq!(send_code, Some(0));
    assert_eq!(
        send_json.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        assert_eq!(
            guard
                .runtime()
                .session_backend()
                .written_input(SessionId::new(1)),
            Some(&b"cargo test\x03\x1b\t\x1b[A\r"[..])
        );
    }

    let (read_code, read_json) = run_ctl_cli_command(&["ctl", "read", "--socket", &sock_str])?;
    assert_eq!(read_code, Some(0));
    assert_eq!(
        read_json.get("text").and_then(JsonValue::as_str),
        Some("agent waiting")
    );
    assert_eq!(read_json.get("cols").and_then(JsonValue::as_u64), Some(80));
    assert_eq!(read_json.get("rows").and_then(JsonValue::as_u64), Some(24));

    let mcp_responses = run_mcp_cli_session(
        &["mcp", "--socket", &sock_str, "--config", &cfg_str],
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_keys","arguments":{"session_id":1,"text":"blocked"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_terminal","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"close_session","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"quit","arguments":{}}}"#,
        ],
    )?;
    for resp in &mcp_responses {
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_CAPABILITY_DENIED),
            "MCP must remain fail-closed on same listener: {}",
            resp.to_json_string()
        );
    }

    let (close_code, close_json) =
        run_ctl_cli_command(&["ctl", "sessions", "close", "--socket", &sock_str])?;
    assert_eq!(close_code, Some(0));
    assert_eq!(
        close_json.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        close_json.get("session_id").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        close_json
            .get("remaining_sessions")
            .and_then(JsonValue::as_u64),
        Some(1)
    );

    let (quit_code, quit_json) = run_ctl_cli_command(&["ctl", "quit", "--socket", &sock_str])?;
    assert_eq!(quit_code, Some(0));
    assert_eq!(
        quit_json.get("quitting").and_then(JsonValue::as_bool),
        Some(true)
    );
    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        assert!(guard.quit_requested());
    }

    let missing_sock = dir.path().join("missing.sock");
    let missing_str = missing_sock.to_string_lossy().into_owned();
    let (err_code, err_json) =
        run_ctl_cli_command(&["ctl", "sessions", "list", "--socket", &missing_str])?;
    assert_eq!(err_code, Some(1));
    assert_eq!(
        err_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("server_unavailable")
    );

    let (usage_code, usage_json) = run_ctl_cli_command(&["ctl", "sessions", "cycle", "sideways"])?;
    assert_eq!(usage_code, Some(2));
    assert_eq!(
        usage_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("invalid_arguments")
    );

    let (focus_id_code, focus_id_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "focus",
        "2",
        "--no-activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(focus_id_code, Some(0));
    assert_eq!(
        focus_id_json
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(2)
    );

    let (paste_code, _) = run_ctl_cli_command(&[
        "ctl",
        "send",
        "--session",
        "2",
        "--text",
        "-v",
        "--paste",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(paste_code, Some(0));

    let (read_s2_code, read_s2_json) =
        run_ctl_cli_command(&["ctl", "read", "--session", "2", "--socket", &sock_str])?;
    assert_eq!(read_s2_code, Some(0));
    assert_eq!(
        read_s2_json.get("session_id").and_then(JsonValue::as_u64),
        Some(2)
    );

    let (close_s2_code, close_s2_json) =
        run_ctl_cli_command(&["ctl", "sessions", "close", "2", "--socket", &sock_str])?;
    assert_eq!(close_s2_code, Some(0));
    assert_eq!(
        close_s2_json.get("session_id").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        close_s2_json
            .get("remaining_sessions")
            .and_then(JsonValue::as_u64),
        Some(0)
    );

    let unsafe_sock = dir.path().join("unsafe.sock");
    let _unsafe_listener = UnixListener::bind(&unsafe_sock)?;
    fs::set_permissions(&unsafe_sock, Permissions::from_mode(0o666))?;
    let unsafe_str = unsafe_sock.to_string_lossy().into_owned();
    let (unsafe_code, unsafe_json) =
        run_ctl_cli_command(&["ctl", "sessions", "list", "--socket", &unsafe_str])?;
    assert_eq!(unsafe_code, Some(1));
    assert_eq!(
        unsafe_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("unsafe_socket")
    );

    let old_sock = dir.path().join("legacy-ctl.sock");
    let old_listener = UnixListener::bind(&old_sock)?;
    fs::set_permissions(&old_sock, Permissions::from_mode(0o600))?;
    let old_thread = thread::spawn(move || {
        if let Ok((stream, _)) = old_listener.accept()
            && let Ok(mut writer) = stream.try_clone()
        {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                let _ = writeln!(
                    writer,
                    r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32601,"message":"unsupported control socket method `ctl/call`"}}}}"#
                );
                let _ = writer.flush();
            }
        }
    });
    let old_str = old_sock.to_string_lossy().into_owned();
    let (old_code, old_json) = run_ctl_cli_command(&["ctl", "activate", "--socket", &old_str])?;
    assert_eq!(old_code, Some(1));
    assert_eq!(
        old_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("unsupported_method")
    );
    old_thread
        .join()
        .map_err(|_| "legacy ctl listener thread panicked")?;

    let mut help_cmd = Command::new(env!("CARGO_BIN_EXE_owo-mux"));
    help_cmd
        .args(["ctl", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let help_out = spawn_command_guarded(&mut help_cmd)?.wait_with_output()?;
    assert_eq!(help_out.status.code(), Some(0));
    let help_stdout = String::from_utf8(help_out.stdout)?;
    assert!(help_stdout.contains("owo-mux ctl sessions create"));
    Ok(())
}

#[test]
fn ctl_cli_parser_covers_tier4_state_panels_theme_keep_alive_artifact_wasm_and_tickets()
-> TestResult {
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "state".into()])?,
        CliCommand::Ctl {
            command: ControlCommand::GetState,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "state".into(),
            "--socket".into(),
            "/tmp/s.sock".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::GetState,
            socket_path: Some(PathBuf::from("/tmp/s.sock")),
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "list".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListPanels,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "toggle".into(),
            "buddies".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::TogglePanel {
                slot: PanelSlot::BuddiesSliver,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "set-layout".into(),
            "--preset".into(),
            "review".into(),
            "--sidebar".into(),
            "false".into(),
            "--buddies".into(),
            "true".into(),
            "--tickets".into(),
            "false".into(),
            "--artifact".into(),
            "true".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetLayout {
                preset: Some(LayoutPreset::Review),
                sidebar: Some(false),
                buddies_sliver: Some(true),
                tickets: Some(false),
                artifact: Some(true),
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "set-layout".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "set-layout".into(),
            "--sidebar".into(),
            "maybe".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--sidebar",
            ..
        })
    ));
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "panels".into(),
            "reset-layout".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ResetLayout,
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "theme".into(),
            "set".into(),
            "nord".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetTheme {
                preset: Some(ThemePreset::Nord),
                custom_palette_id: None,
                overrides: ThemeOverrides::default(),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "theme".into(),
            "set".into(),
            "neon-pink".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetTheme {
                preset: None,
                custom_palette_id: Some("neon-pink".into()),
                overrides: ThemeOverrides::default(),
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "theme".into(),
            "set".into(),
            "../neon-pink".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "keep-alive".into(),
            "status".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::GetKeepAliveStatus,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "keep-alive".into(),
            "toggle".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ToggleKeepAlive,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "keep-alive".into(),
            "popover".into(),
            "open".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetKeepAlivePopover {
                action: PopoverAction::Open,
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "keep-alive".into(),
            "popover".into(),
            "blink".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "open".into(),
            "--url".into(),
            "https://example.com/report".into(),
            "--title".into(),
            "Report".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::OpenArtifact {
                target: "https://example.com/report".into(),
                title: Some("Report".into()),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "open".into(),
            "--path".into(),
            "/tmp/index.html".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::OpenArtifact {
                target: "/tmp/index.html".into(),
                title: None,
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "open".into(),
            "--url".into(),
            "https://example.com".into(),
            "--path".into(),
            "/tmp/index.html".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "open".into(),
            "--url".into(),
            "/tmp/index.html".into(),
        ]),
        Err(CliError::InvalidValue { flag: "--url", .. })
    ));
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "open".into(),
            "--path".into(),
            "https://example.com".into(),
        ]),
        Err(CliError::InvalidValue { flag: "--path", .. })
    ));
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "reload".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ReloadPanel { panel_id: None },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "artifact".into(),
            "close".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CloseArtifact,
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "wasm".into(),
            "register".into(),
            "--id".into(),
            "perf-graph".into(),
            "--title".into(),
            "Perf Graph".into(),
            "--path".into(),
            "/tmp/perf-wasm".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::RegisterWasmPanel {
                id: "perf-graph".into(),
                path: "/tmp/perf-wasm".into(),
                title: Some("Perf Graph".into()),
                open: true,
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "wasm".into(),
            "register".into(),
            "--id".into(),
            "sidebar".into(),
            "--path".into(),
            "/tmp/perf-wasm".into(),
        ]),
        Err(CliError::InvalidValue { flag: "--id", .. })
    ));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "list".into(),
            "--state".into(),
            "frontier".into(),
            "--repo".into(),
            "owo-workshop/owo-mux".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListTickets {
                state: Some(TicketState::Frontier),
                repository: Some(RepoSlug::parse("owo-workshop/owo-mux")?),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "filter".into(),
            "current-repo".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetTicketFilter {
                filter: TicketFilter::CurrentRepo,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "refresh".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ReloadPanel {
                panel_id: Some("tickets".into()),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "focus".into(),
            "owo-workshop/owo-mux#37".into(),
            "--no-activate".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::FocusTicket {
                ticket_id: TicketId::new("owo-workshop/owo-mux#37"),
                activate: false,
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "dispatch".into(),
            "owo-workshop/owo-mux#37".into(),
            "--host".into(),
            "devbox".into(),
            "--agent".into(),
            "codex".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::DispatchTicket {
                ticket_id: TicketId::new("owo-workshop/owo-mux#37"),
                host_id: Some(HostId::new("devbox")),
                agent: Some("codex".into()),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "launcher".into(),
            "open".into(),
            "owo-workshop/owo-mux#37".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::OpenTicketLauncher {
                ticket_id: TicketId::new("owo-workshop/owo-mux#37"),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "launcher".into(),
            "select-host".into(),
            "devbox".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SelectLauncherHost {
                host_id: HostId::new("devbox"),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "launcher".into(),
            "select-agent".into(),
            "claude".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SelectLauncherAgent {
                agent: "claude".into(),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "launcher".into(),
            "confirm".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ConfirmTicketLauncher,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "tickets".into(),
            "launcher".into(),
            "cancel".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CancelTicketLauncher,
            socket_path: None,
        }
    );

    let usage = cli_usage_text();
    for fragment in [
        "owo-mux ctl state",
        "owo-mux ctl panels list",
        "owo-mux ctl panels toggle",
        "owo-mux ctl panels set-layout",
        "owo-mux ctl panels reset-layout",
        "owo-mux ctl theme set",
        "owo-mux ctl keep-alive status",
        "owo-mux ctl keep-alive toggle",
        "owo-mux ctl keep-alive popover",
        "owo-mux ctl artifact open",
        "owo-mux ctl artifact reload",
        "owo-mux ctl artifact close",
        "owo-mux ctl wasm register",
        "owo-mux ctl tickets list",
        "owo-mux ctl tickets filter",
        "owo-mux ctl tickets refresh",
        "owo-mux ctl tickets focus",
        "owo-mux ctl tickets dispatch",
        "owo-mux ctl tickets launcher",
    ] {
        assert!(usage.contains(fragment), "usage missing `{fragment}`");
    }
    Ok(())
}

#[test]
fn ctl_cli_binary_drives_state_panels_theme_keep_alive_artifacts_wasm_and_tickets_end_to_end()
-> TestResult {
    let dir = ShortTempDir::new("ctl-tier4")?;
    let socket_path = dir.path().join("control.sock");
    let sock_str = socket_path.to_string_lossy().into_owned();
    let default_config = dir.path().join("empty.toml");
    fs::write(&default_config, "")?;
    let cfg_str = default_config.to_string_lossy().into_owned();

    let wasm_dir = dir.path().join("viz");
    fs::create_dir_all(&wasm_dir)?;
    fs::write(
        wasm_dir.join("index.html"),
        "<!doctype html><canvas></canvas>",
    )?;
    fs::write(wasm_dir.join("app.wasm"), SAMPLE_MINIMAL_WASM)?;
    let wasm_str = wasm_dir.to_string_lossy().into_owned();

    let mut sim_inner = SimControlServer::new_with_local_session()?;
    sim_inner.runtime_mut().register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    sim_inner.set_host_connection_status(HostId::new("devbox"), HostConnectionStatus::Connected);
    sim_inner.set_power_environment(PowerEnvironment {
        source: PowerSource::Ac,
        external_display_connected: true,
    })?;
    sim_inner.set_tickets(vec![
        sample_ticket(37, "Tier 4 CLI parity")?,
        sample_ticket(38, "Second ticket")?,
    ]);
    let sim = Arc::new(Mutex::new(sim_inner));
    let _listener =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

    let (state_code, state_json) = run_ctl_cli_command(&["ctl", "state", "--socket", &sock_str])?;
    assert_eq!(state_code, Some(0));
    assert_eq!(
        state_json
            .get("hosts")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );
    assert_eq!(
        state_json
            .get("theme")
            .and_then(|t| t.get("preset"))
            .and_then(JsonValue::as_str),
        Some("midnight")
    );

    let (plist_code, plist_json) =
        run_ctl_cli_command(&["ctl", "panels", "list", "--socket", &sock_str])?;
    assert_eq!(plist_code, Some(0));
    assert_eq!(
        plist_json
            .get("panels")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(6)
    );

    let (ptog_code, ptog_json) =
        run_ctl_cli_command(&["ctl", "panels", "toggle", "sidebar", "--socket", &sock_str])?;
    assert_eq!(ptog_code, Some(1));
    assert_eq!(
        ptog_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("execution_failed")
    );

    let (tickets_tog_code, tickets_tog_json) =
        run_ctl_cli_command(&["ctl", "panels", "toggle", "tickets", "--socket", &sock_str])?;
    assert_eq!(tickets_tog_code, Some(0));
    assert_eq!(
        tickets_tog_json.get("visible").and_then(JsonValue::as_bool),
        Some(false)
    );

    let (term_tog_code, term_tog_json) =
        run_ctl_cli_command(&["ctl", "panels", "toggle", "terminal", "--socket", &sock_str])?;
    assert_eq!(term_tog_code, Some(1));
    assert_eq!(
        term_tog_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("execution_failed")
    );

    let (play_code, play_json) = run_ctl_cli_command(&[
        "ctl",
        "panels",
        "set-layout",
        "--preset",
        "review",
        "--buddies",
        "false",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(play_code, Some(0));
    assert_eq!(
        play_json.get("artifact").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        play_json.get("buddies_sliver").and_then(JsonValue::as_bool),
        Some(false)
    );

    let (pres_code, pres_json) =
        run_ctl_cli_command(&["ctl", "panels", "reset-layout", "--socket", &sock_str])?;
    assert_eq!(pres_code, Some(0));
    assert_eq!(
        pres_json.get("preset").and_then(JsonValue::as_str),
        Some("default")
    );

    let (theme_code, theme_json) =
        run_ctl_cli_command(&["ctl", "theme", "set", "nord", "--socket", &sock_str])?;
    assert_eq!(theme_code, Some(0));
    assert_eq!(
        theme_json.get("preset").and_then(JsonValue::as_str),
        Some("nord")
    );

    let (ka_init_code, ka_init_json) =
        run_ctl_cli_command(&["ctl", "keep-alive", "status", "--socket", &sock_str])?;
    assert_eq!(ka_init_code, Some(0));
    assert_eq!(
        ka_init_json.get("enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        ka_init_json
            .get("popover_open")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let (ka_tog_off_code, ka_tog_off_json) =
        run_ctl_cli_command(&["ctl", "keep-alive", "toggle", "--socket", &sock_str])?;
    assert_eq!(ka_tog_off_code, Some(0));
    assert_eq!(
        ka_tog_off_json.get("enabled").and_then(JsonValue::as_bool),
        Some(false)
    );

    let (ka_tog_code, ka_tog_json) =
        run_ctl_cli_command(&["ctl", "keep-alive", "toggle", "--socket", &sock_str])?;
    assert_eq!(ka_tog_code, Some(0));
    assert_eq!(
        ka_tog_json.get("enabled").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (ka_pop_open_code, ka_pop_open_json) = run_ctl_cli_command(&[
        "ctl",
        "keep-alive",
        "popover",
        "open",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(ka_pop_open_code, Some(1));
    assert_eq!(
        ka_pop_open_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("execution_failed")
    );

    let (ka_pop_close_code, ka_pop_close_json) = run_ctl_cli_command(&[
        "ctl",
        "keep-alive",
        "popover",
        "close",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(ka_pop_close_code, Some(0));
    assert_eq!(
        ka_pop_close_json
            .get("popover_open")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let (ka_stat_code, ka_stat_json) =
        run_ctl_cli_command(&["ctl", "keep-alive", "status", "--socket", &sock_str])?;
    assert_eq!(ka_stat_code, Some(0));
    assert_eq!(
        ka_stat_json.get("enabled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        ka_stat_json
            .get("popover_open")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let (art_open_code, art_open_json) = run_ctl_cli_command(&[
        "ctl",
        "artifact",
        "open",
        "--url",
        "https://example.com/live",
        "--title",
        "Live",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(art_open_code, Some(0));
    assert_eq!(
        art_open_json.get("kind").and_then(JsonValue::as_str),
        Some("live_url")
    );
    assert_eq!(
        art_open_json.get("opened_in").and_then(JsonValue::as_str),
        Some("default_browser")
    );

    let (art_path_code, _) = run_ctl_cli_command(&[
        "ctl", "artifact", "open", "--path", &wasm_str, "--socket", &sock_str,
    ])?;
    assert_eq!(art_path_code, Some(0));

    let (art_rel_code, art_rel_json) =
        run_ctl_cli_command(&["ctl", "artifact", "reload", "--socket", &sock_str])?;
    assert_eq!(art_rel_code, Some(0));
    assert_eq!(
        art_rel_json.get("reloaded").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (art_cls_code, art_cls_json) =
        run_ctl_cli_command(&["ctl", "artifact", "close", "--socket", &sock_str])?;
    assert_eq!(art_cls_code, Some(0));
    assert_eq!(
        art_cls_json.get("closed").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (wasm_code, wasm_json) = run_ctl_cli_command(&[
        "ctl", "wasm", "register", "--id", "viz1", "--title", "Viz One", "--path", &wasm_str,
        "--socket", &sock_str,
    ])?;
    assert_eq!(wasm_code, Some(0));
    assert_eq!(
        wasm_json.get("id").and_then(JsonValue::as_str),
        Some("viz1")
    );

    let (tlist_code, tlist_json) =
        run_ctl_cli_command(&["ctl", "tickets", "list", "--socket", &sock_str])?;
    assert_eq!(tlist_code, Some(0));
    assert_eq!(
        tlist_json
            .get("tickets")
            .and_then(JsonValue::as_array)
            .map(<[_]>::len),
        Some(2)
    );

    let (tfilt_code, tfilt_json) = run_ctl_cli_command(&[
        "ctl", "tickets", "filter", "frontier", "--socket", &sock_str,
    ])?;
    assert_eq!(tfilt_code, Some(0));
    assert_eq!(
        tfilt_json.get("filter").and_then(JsonValue::as_str),
        Some("frontier")
    );

    let (tref_code, tref_json) =
        run_ctl_cli_command(&["ctl", "tickets", "refresh", "--socket", &sock_str])?;
    assert_eq!(tref_code, Some(0));
    assert_eq!(
        tref_json.get("reloaded").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (lopen_code, lopen_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "open",
        "owo-workshop/owo-mux#37",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(lopen_code, Some(0));
    assert_eq!(
        lopen_json.get("open").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (lhost_code, lhost_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "select-host",
        "devbox",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(lhost_code, Some(0));
    assert_eq!(
        lhost_json.get("host_id").and_then(JsonValue::as_str),
        Some("devbox")
    );

    let (lagent_code, lagent_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "select-agent",
        "claude",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(lagent_code, Some(0));
    assert_eq!(
        lagent_json.get("agent").and_then(JsonValue::as_str),
        Some("claude")
    );

    let (lcan_code, lcan_json) = run_ctl_cli_command(&[
        "ctl", "tickets", "launcher", "cancel", "--socket", &sock_str,
    ])?;
    assert_eq!(lcan_code, Some(0));
    assert_eq!(
        lcan_json.get("open").and_then(JsonValue::as_bool),
        Some(false)
    );

    let (lopen2_code, _) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "open",
        "owo-workshop/owo-mux#37",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(lopen2_code, Some(0));

    let (lconf_code, lconf_json) = run_ctl_cli_command(&[
        "ctl", "tickets", "launcher", "confirm", "--socket", &sock_str,
    ])?;
    assert_eq!(lconf_code, Some(0));
    let launched_session_id = lconf_json
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id")?;

    let (tfocus_code, tfocus_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "focus",
        "owo-workshop/owo-mux#37",
        "--no-activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(tfocus_code, Some(0));
    assert_eq!(
        tfocus_json
            .get("active_session_id")
            .and_then(JsonValue::as_u64),
        Some(launched_session_id)
    );

    let (tdisp_code, tdisp_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "dispatch",
        "owo-workshop/owo-mux#38",
        "--host",
        "devbox",
        "--agent",
        "codex",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(tdisp_code, Some(0));
    assert_eq!(
        tdisp_json.get("host_id").and_then(JsonValue::as_str),
        Some("devbox")
    );

    let mcp_responses = run_mcp_cli_session(
        &["mcp", "--socket", &sock_str, "--config", &cfg_str],
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"open_ticket_launcher","arguments":{"ticket_id":"owo-workshop/owo-mux#38"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"select_launcher_host","arguments":{"host_id":"devbox"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"select_launcher_agent","arguments":{"agent":"claude"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"confirm_ticket_launcher","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"cancel_ticket_launcher","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"dispatch_ticket","arguments":{"ticket_id":"owo-workshop/owo-mux#38"}}}"#,
        ],
    )?;
    for resp in &mcp_responses {
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(JSONRPC_CAPABILITY_DENIED)
        );
    }

    Ok(())
}

fn run_ctl_cli_command_with_env(
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<(Option<i32>, JsonValue), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_owo-mux"));
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = spawn_command_guarded(&mut cmd)?.wait_with_output()?;
    let stdout = String::from_utf8(output.stdout)?;
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "owo-mux ctl must emit JSON on stdout (stderr: {})",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.code(), parse_json(trimmed)?))
}

fn write_executable_mock_script(
    dir: &Path,
    name: &str,
    body: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let script_path = dir.join(name);
    fs::write(&script_path, body)?;
    fs::set_permissions(&script_path, Permissions::from_mode(0o755))?;
    Ok(script_path)
}

#[test]
fn ctl_cli_parser_covers_settings_ui_and_screenshot_subcommands() -> TestResult {
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "get".into()
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::GetSettings,
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--theme".into(),
            "monochrome_dark".into(),
            "--attention-color".into(),
            "cyan".into(),
            "--icon-pack".into(),
            "standard".into(),
            "--apply-to-all".into(),
            "--show-inline-buddies".into(),
            "false".into(),
            "--default-sidebar-mode".into(),
            "condensed".into(),
            "--terminal-font-size".into(),
            "16".into(),
            "--ambient-visible".into(),
            "true".into(),
            "--ambient-preset".into(),
            "lava_flow".into(),
            "--dangerously-skip-permissions".into(),
            "true".into(),
            "--confirm-close-session".into(),
            "false".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: Some(ThemePreset::MonochromeDark),
                custom_palette_id: None,
                attention_color: Some(AttentionColorUpdate::Color(0x22D3EE)),
                icon_pack: Some(IconPackId::OwOStandard),
                custom_buddy_id: None,
                apply_to_all: true,
                show_inline_buddies: Some(false),
                default_sidebar_mode: Some(DefaultSidebarMode::Condensed),
                terminal_font_size_px: Some(16),
                ambient_visible: Some(true),
                ambient_preset: Some(AmbientPreset::LavaFlow),
                custom_ambient_id: None,
                dangerously_skip_permissions: Some(true),
                confirm_close_session: Some(false),
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--dangerously-skip-permissions".into(),
            "false".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                dangerously_skip_permissions: Some(false),
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--confirm-close-session".into(),
            "true".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                confirm_close_session: Some(true),
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--ambient-visible".into(),
            "true".into(),
            "--ambient-preset".into(),
            "aquarium".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: Some(true),
                ambient_preset: Some(AmbientPreset::Aquarium),
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--ambient-visible".into(),
            "false".into(),
            "--ambient-preset".into(),
            "space".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: Some(false),
                ambient_preset: Some(AmbientPreset::Space),
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--ambient-visible".into(),
            "true".into(),
            "--ambient-preset".into(),
            "assembly_line".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: Some(true),
                ambient_preset: Some(AmbientPreset::AssemblyLine),
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--ambient-visible".into(),
            "true".into(),
            "--ambient-preset".into(),
            "corridor_crawl".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: Some(true),
                ambient_preset: Some(AmbientPreset::CorridorCrawl),
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--ambient-visible".into(),
            "true".into(),
            "--ambient-preset".into(),
            "torchlit_dungeon".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: Some(true),
                ambient_preset: Some(AmbientPreset::TorchlitDungeon),
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--keep-alive".into(),
            "false".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                keep_alive_enabled: Some(false),
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "system-monitor".into(),
            "open".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::SystemMonitor { open: true },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "system-monitor".into(),
            "close".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::SystemMonitor { open: false },
            },
            socket_path: None,
        }
    );

    let usage = owo_mux_app::control_socket::cli_usage_text();
    assert!(usage.contains("aquarium|space|assembly_line|corridor_crawl|torchlit_dungeon"));
    assert!(usage.contains("owo-mux ctl ui session-tracker (open | close)"));
    assert!(usage.contains("owo-mux ctl ui runbook-popover (open --ticket <ticket_id> | close)"));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "session-tracker".into(),
            "open".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::SessionTracker { open: true },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "session-tracker".into(),
            "close".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::SessionTracker { open: false },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "runbook-popover".into(),
            "open".into(),
            "--ticket".into(),
            "acme/alpha#101".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::RunbookPopover {
                    open: true,
                    ticket_id: Some(TicketId::new("acme/alpha#101")),
                },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "runbook-popover".into(),
            "close".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::RunbookPopover {
                    open: false,
                    ticket_id: None,
                },
            },
            socket_path: None,
        }
    );

    let missing_sysmon_action = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "ui".into(),
        "system-monitor".into(),
    ]);
    assert!(
        matches!(
            missing_sysmon_action,
            Err(CliError::MissingSubcommand("owo-mux ctl ui system-monitor"))
                | Err(CliError::MissingValue(_))
        ),
        "expected owo-mux branded error for missing system-monitor action, got {missing_sysmon_action:?}"
    );
    if let Err(err) = missing_sysmon_action {
        let rendered = err.to_string();
        assert!(
            !rendered.contains("code-buddy"),
            "system-monitor CLI error must not contain stale code-buddy branding: {rendered}"
        );
    }

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--confirm-close-session".into(),
            "maybe".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--confirm-close-session",
            ..
        })
    ));

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--confirm-close-session".into(),
            "true".into(),
            "--confirm-close-session".into(),
            "false".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--confirm-close-session",
            ..
        })
    ));

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--dangerously-skip-permissions".into(),
            "maybe".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--dangerously-skip-permissions",
            ..
        })
    ));

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into()
        ]),
        Err(CliError::InvalidValue { .. })
    ));

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--terminal-font-size".into(),
            "99".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "settings".into(),
            "open".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::Settings {
                    open: true,
                    tab: None,
                },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "ticket-detail".into(),
            "open".into(),
            "--ticket".into(),
            "OwO-Workshop/owo-mux#137".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::TicketDetail {
                    open: true,
                    ticket_id: Some(TicketId::new("OwO-Workshop/owo-mux#137")),
                },
            },
            socket_path: None,
        }
    );

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "ticket-detail".into(),
            "open".into(),
        ]),
        Err(CliError::MissingValue("--ticket"))
    ));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "command-palette".into(),
            "open".into(),
            "--query".into(),
            ">theme".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::CommandPalette {
                    open: true,
                    query: Some(">theme".into()),
                },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "icon-picker".into(),
            "open".into(),
            "--session".into(),
            "2".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::IconPicker {
                    open: true,
                    session_id: Some(SessionId::new(2)),
                },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "sidebar-mode".into(),
            "condensed".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::SidebarMode(SidebarMode::Condensed),
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "right-tab".into(),
            "artifacts".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::RightTab(RightDrawerTab::Artifact),
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "screenshot".into()])?,
        CliCommand::Ctl {
            command: ControlCommand::CaptureScreenshot {
                window: ScreenshotWindow::Main,
                open: false,
                output: None,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "screenshot".into(),
            "--window".into(),
            "settings".into(),
            "--open".into(),
            "--output".into(),
            "/tmp/settings.png".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::CaptureScreenshot {
                window: ScreenshotWindow::Settings,
                open: true,
                output: Some("/tmp/settings.png".into()),
            },
            socket_path: None,
        }
    );

    Ok(())
}

#[test]
fn ctl_settings_ui_and_screenshot_end_to_end_with_mock_screencapture() -> TestResult {
    let temp = ShortTempDir::new("s137")?;
    let sock_path = temp.path().join("control.sock");
    let sock_str = sock_path.to_string_lossy().to_string();

    let mut sim_inner = SimControlServer::new_with_local_session()?;
    sim_inner.set_tickets(vec![sample_ticket(137, "Agent Settings & Screenshots")?]);
    let sim = Arc::new(Mutex::new(sim_inner));
    let _listener = spawn_sim_listener(sock_path.clone(), McpPolicy::default(), Arc::clone(&sim))?;

    let (set_code, set_json) = run_ctl_cli_command(&[
        "ctl",
        "settings",
        "set",
        "--theme",
        "monochrome_dark",
        "--attention-color",
        "#22D3EE",
        "--icon-pack",
        "agent",
        "--apply-to-all",
        "--terminal-font-size",
        "17",
        "--ambient-visible",
        "true",
        "--ambient-preset",
        "breathing_moire",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(set_code, Some(0));
    assert_eq!(
        set_json.get("theme_preset").and_then(JsonValue::as_str),
        Some("monochrome_dark")
    );
    assert_eq!(
        set_json.get("attention_color").and_then(JsonValue::as_str),
        Some("#22D3EE")
    );
    assert_eq!(
        set_json.get("icon_pack").and_then(JsonValue::as_str),
        Some("agent")
    );
    assert_eq!(
        set_json
            .get("terminal_font_size_px")
            .and_then(JsonValue::as_u64),
        Some(17)
    );
    assert_eq!(
        set_json.get("ambient_visible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        set_json.get("ambient_preset").and_then(JsonValue::as_str),
        Some("breathing_moire")
    );

    let (get_code, get_json) =
        run_ctl_cli_command(&["ctl", "settings", "get", "--socket", &sock_str])?;
    assert_eq!(get_code, Some(0));
    assert_eq!(get_json, set_json);

    let (ui_code, ui_json) =
        run_ctl_cli_command(&["ctl", "ui", "kanban", "open", "--socket", &sock_str])?;
    assert_eq!(ui_code, Some(0));
    assert_eq!(
        ui_json
            .get("ui")
            .and_then(|u| u.get("kanban_open"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let args_log = temp.path().join("args.log");
    let ok_script = write_executable_mock_script(
        temp.path(),
        "mock-screencapture-ok.sh",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nout=\"\"\nfor arg in \"$@\"; do out=\"$arg\"; done\nprintf '\\211PNG\\r\\n\\032\\nFAKEPNGDATA' > \"$out\"\n",
            args_log.display()
        ),
    )?;
    let ok_script_str = ok_script.to_string_lossy().to_string();
    let main_png = temp.path().join("main-shot.png");
    let main_png_str = main_png.to_string_lossy().to_string();

    let (shot_code, shot_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--window",
            "main",
            "--output",
            &main_png_str,
            "--socket",
            &sock_str,
        ],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(shot_code, Some(0));
    assert_eq!(
        shot_json.get("window").and_then(JsonValue::as_str),
        Some("main")
    );
    assert_eq!(
        shot_json.get("window_id").and_then(JsonValue::as_u64),
        Some(1001)
    );
    assert_eq!(
        shot_json.get("path").and_then(JsonValue::as_str),
        Some(main_png_str.as_str())
    );
    assert!(
        shot_json
            .get("bytes")
            .and_then(JsonValue::as_u64)
            .is_some_and(|b| b >= 8)
    );
    let recorded_args = fs::read_to_string(&args_log)?;
    let arg_lines: Vec<&str> = recorded_args.lines().collect();
    assert_eq!(
        arg_lines,
        vec!["-l", "1001", "-x", "-o", main_png_str.as_str()]
    );

    let isolated_home = temp.path().join("default-shot-home");
    fs::create_dir_all(&isolated_home)?;
    let isolated_home_str = isolated_home.to_string_lossy().to_string();
    let (default_shot_code, default_shot_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--window",
            "main",
            "--socket",
            &sock_str,
        ],
        &[
            ("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str),
            ("HOME", &isolated_home_str),
        ],
    )?;
    assert_eq!(default_shot_code, Some(0));
    let expected_cache_dir = isolated_home.join("Library/Caches/owo-mux/screenshots");
    let expected_prefix = expected_cache_dir.to_string_lossy().to_string();
    let default_shot_path = default_shot_json
        .get("path")
        .and_then(JsonValue::as_str)
        .ok_or("default screenshot response missing path")?;
    assert!(
        default_shot_path.starts_with(&expected_prefix),
        "expected default screenshot under {expected_prefix}, got {default_shot_path}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&expected_cache_dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    let closed_png = temp.path().join("closed-settings.png");
    let closed_png_str = closed_png.to_string_lossy().to_string();
    let (closed_code, closed_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--window",
            "settings",
            "--output",
            &closed_png_str,
            "--socket",
            &sock_str,
        ],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(closed_code, Some(1));
    assert_eq!(
        closed_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("execution_failed")
    );
    assert!(
        closed_json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str)
            .is_some_and(|msg| msg.contains("--open"))
    );

    let settings_png = temp.path().join("settings-shot.png");
    let settings_png_str = settings_png.to_string_lossy().to_string();
    let (open_shot_code, open_shot_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--window",
            "settings",
            "--open",
            "--output",
            &settings_png_str,
            "--socket",
            &sock_str,
        ],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(open_shot_code, Some(0));
    assert_eq!(
        open_shot_json.get("window").and_then(JsonValue::as_str),
        Some("settings")
    );
    assert_eq!(
        open_shot_json.get("window_id").and_then(JsonValue::as_u64),
        // Settings is a webview Session in the main window now (#365).
        Some(1001)
    );

    let tcc_script = write_executable_mock_script(
        temp.path(),
        "mock-screencapture-tcc.sh",
        "#!/bin/sh\necho 'could not create image from window' >&2\nexit 1\n",
    )?;
    let tcc_script_str = tcc_script.to_string_lossy().to_string();
    let tcc_png = temp.path().join("tcc-denied.png");
    let tcc_png_str = tcc_png.to_string_lossy().to_string();
    let (tcc_code, tcc_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--output",
            &tcc_png_str,
            "--socket",
            &sock_str,
        ],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &tcc_script_str)],
    )?;
    assert_eq!(tcc_code, Some(1));
    assert!(
        tcc_json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str)
            .is_some_and(|msg| msg.contains("Screen & System Audio Recording"))
    );

    let bad_png_script = write_executable_mock_script(
        temp.path(),
        "mock-screencapture-badpng.sh",
        "#!/bin/sh\nout=\"\"\nfor arg in \"$@\"; do out=\"$arg\"; done\nprintf 'NOT_A_PNG_HEADER' > \"$out\"\n",
    )?;
    let bad_png_script_str = bad_png_script.to_string_lossy().to_string();
    let corrupt_png = temp.path().join("corrupt.png");
    let corrupt_png_str = corrupt_png.to_string_lossy().to_string();
    let (bad_code, bad_json) = run_ctl_cli_command_with_env(
        &[
            "ctl",
            "screenshot",
            "--output",
            &corrupt_png_str,
            "--socket",
            &sock_str,
        ],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &bad_png_script_str)],
    )?;
    assert_eq!(bad_code, Some(1));
    assert!(
        bad_json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str)
            .is_some_and(|msg| msg.contains("PNG"))
    );

    let default_cfg = temp.path().join("mcp-default.toml");
    fs::write(&default_cfg, "[mcp]\nallow_orchestrate = false\n")?;
    let default_cfg_str = default_cfg.to_string_lossy().to_string();
    let mcp_denied_png = temp.path().join("mcp-denied.png");
    let mcp_denied_req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"capture_screenshot","arguments":{{"window":"main","output":"{}"}}}}}}"#,
        mcp_denied_png.display()
    );
    let denied_responses = run_mcp_cli_session_with_env(
        &[
            "mcp",
            "--allow-orchestrate",
            "--socket",
            &sock_str,
            "--config",
            &default_cfg_str,
        ],
        &[&mcp_denied_req],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(
        denied_responses[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(JSONRPC_CAPABILITY_DENIED)
    );
    assert!(!mcp_denied_png.exists());

    drop(_listener);
    let _orchestrate_listener =
        spawn_sim_listener(sock_path, McpPolicy::with_orchestrate(true), sim)?;
    let mcp_ok_png = temp.path().join("mcp-main.png");
    let mcp_ok_req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"capture_screenshot","arguments":{{"window":"main","output":"{}"}}}}}}"#,
        mcp_ok_png.display()
    );
    let ok_responses = run_mcp_cli_session_with_env(
        &[
            "mcp",
            "--allow-orchestrate",
            "--socket",
            &sock_str,
            "--config",
            &default_cfg_str,
        ],
        &[&mcp_ok_req],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(
        ok_responses[0]
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(mcp_ok_png.exists());

    let (dash_code, dash_json) = run_ctl_cli_command_with_env(
        &["ctl", "screenshot", "--output=-c", "--socket", &sock_str],
        &[("OWO_MUX_SCREENCAPTURE_BIN", &ok_script_str)],
    )?;
    assert_eq!(dash_code, Some(1));
    assert_eq!(
        dash_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("invalid_params")
    );

    Ok(())
}

#[test]
fn ctl_notification_settings_and_toast_commands_parse_and_execute_end_to_end() -> TestResult {
    let parsed_settings = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--toast-enabled".into(),
        "true".into(),
        "--bell-enabled".into(),
        "false".into(),
        "--auto-dismiss".into(),
        "false".into(),
        "--auto-dismiss-secs".into(),
        "15".into(),
        "--notify-on-attention".into(),
        "true".into(),
        "--notify-on-error".into(),
        "true".into(),
        "--notify-on-info".into(),
        "false".into(),
        "--toast-info-color".into(),
        "#38BDF8".into(),
        "--toast-attention-color".into(),
        "amber".into(),
        "--toast-error-color".into(),
        "#EF4444".into(),
        "--toast-success-color".into(),
        "default".into(),
    ])?;
    assert_eq!(
        parsed_settings,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                notifications: owo_mux_core::NotificationSettingsUpdate {
                    toast_enabled: Some(true),
                    bell_enabled: Some(false),
                    auto_dismiss: Some(false),
                    auto_dismiss_secs: Some(15),
                    notify_on_attention: Some(true),
                    notify_on_error: Some(true),
                    notify_on_info: Some(false),
                    toast_info_color: Some(AttentionColorUpdate::Color(0x38BDF8)),
                    toast_attention_color: Some(AttentionColorUpdate::Color(0xFBBF24)),
                    toast_error_color: Some(AttentionColorUpdate::Color(0xEF4444)),
                    toast_success_color: Some(AttentionColorUpdate::Default),
                },
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--auto-dismiss-secs".into(),
            "1".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--auto-dismiss-secs",
            ..
        })
    ));

    let parsed_send = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "toast".into(),
        "send".into(),
        "--kind".into(),
        "error".into(),
        "--title".into(),
        "Host devbox offline".into(),
        "--body".into(),
        "SSH timed out".into(),
        "--action".into(),
        "configure".into(),
    ])?;
    assert_eq!(
        parsed_send,
        CliCommand::Ctl {
            command: ControlCommand::SendToast {
                kind: owo_mux_core::ToastKind::Error,
                title: "Host devbox offline".into(),
                body: Some("SSH timed out".into()),
                session_id: None,
                action: Some(owo_mux_core::ToastActionRequest::OpenSettings),
                action_label: None,
            },
            socket_path: None,
        }
    );

    let parsed_dismiss = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "toast".into(),
        "dismiss".into(),
        "toast-4".into(),
    ])?;
    assert_eq!(
        parsed_dismiss,
        CliCommand::Ctl {
            command: ControlCommand::DismissToasts {
                toast_id: Some(owo_mux_core::ToastId::new(4)),
            },
            socket_path: None,
        }
    );

    for bad_toast_id in ["+5", "0", "9223372036854775808"] {
        assert!(matches!(
            parse_cli_args([
                "owo-mux".into(),
                "ctl".into(),
                "toast".into(),
                "dismiss".into(),
                bad_toast_id.into(),
            ]),
            Err(CliError::InvalidValue {
                flag: "<toast_id>",
                ..
            })
        ));
    }

    let temp = ShortTempDir::new("ctl-toast")?;
    let sock_path = temp.path().join("control.sock");
    let sock_str = sock_path.to_string_lossy().to_string();
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let _listener = spawn_sim_listener(sock_path, McpPolicy::default(), Arc::clone(&sim))?;

    let (set_code, set_json) = run_ctl_cli_command(&[
        "ctl",
        "settings",
        "set",
        "--auto-dismiss",
        "false",
        "--auto-dismiss-secs",
        "20",
        "--toast-error-color",
        "#EF4444",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(set_code, Some(0));
    assert_eq!(
        set_json
            .get("notifications")
            .and_then(|n| n.get("auto_dismiss"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        set_json
            .get("notifications")
            .and_then(|n| n.get("auto_dismiss_secs"))
            .and_then(JsonValue::as_u64),
        Some(20)
    );

    let (send_code, send_json) = run_ctl_cli_command(&[
        "ctl",
        "toast",
        "send",
        "--kind",
        "error",
        "--title",
        "Host devbox offline",
        "--action",
        "configure",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(send_code, Some(0));
    assert_eq!(
        send_json.get("shown").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        send_json.get("active_count").and_then(JsonValue::as_u64),
        Some(1)
    );

    let (dismiss_code, dismiss_json) =
        run_ctl_cli_command(&["ctl", "toast", "dismiss", "--socket", &sock_str])?;
    assert_eq!(dismiss_code, Some(0));
    assert_eq!(
        dismiss_json.get("dismissed").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        dismiss_json.get("remaining").and_then(JsonValue::as_u64),
        Some(0)
    );

    Ok(())
}

#[test]
fn cli_status_bar_settings_flags_parse_validate_and_round_trip_over_socket() -> TestResult {
    let parsed = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--status-bar-visible".into(),
        "false".into(),
        "--status-bar-show-context-window".into(),
        "true".into(),
        "--status-bar-show-5h-quota".into(),
        "false".into(),
        "--status-bar-show-7d-quota".into(),
        "false".into(),
        "--status-bar-show-pace".into(),
        "false".into(),
        "--status-bar-show-subagents".into(),
        "true".into(),
        "--status-bar-show-folder".into(),
        "false".into(),
        "--status-bar-show-audit-button".into(),
        "false".into(),
        "--status-bar-show-system-summary".into(),
        "false".into(),
    ])?;
    assert_eq!(
        parsed,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate {
                    visible: Some(false),
                    show_context_window: Some(true),
                    show_5h_quota: Some(false),
                    show_7d_quota: Some(false),
                    show_pace: Some(false),
                    show_subagents: Some(true),
                    show_folder: Some(false),
                    show_audit_button: Some(false),
                    show_system_summary: Some(false),
                },
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--status-bar-visible".into(),
            "true".into(),
            "--status-bar-visible".into(),
            "false".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--status-bar-visible",
            ..
        })
    ));

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "set".into(),
            "--status-bar-show-pace".into(),
            "maybe".into(),
        ]),
        Err(CliError::InvalidValue {
            flag: "--status-bar-show-pace",
            ..
        })
    ));

    let temp = ShortTempDir::new("ctl-status-bar")?;
    let sock_path = temp.path().join("control.sock");
    let sock_str = sock_path.to_string_lossy().into_owned();
    let sim = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let _listener = spawn_sim_listener(sock_path, McpPolicy::default(), Arc::clone(&sim))?;

    let (set_code, set_json) = run_ctl_cli_command(&[
        "ctl",
        "settings",
        "set",
        "--status-bar-visible",
        "false",
        "--status-bar-show-pace",
        "false",
        "--status-bar-show-folder",
        "false",
        "--status-bar-show-audit-button",
        "false",
        "--status-bar-show-system-summary",
        "false",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(set_code, Some(0));
    let sb = set_json
        .get("status_bar")
        .and_then(JsonValue::as_object)
        .ok_or("missing status_bar in settings set response")?;
    assert_eq!(sb.get("visible").and_then(JsonValue::as_bool), Some(false));
    assert_eq!(
        sb.get("show_pace").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb.get("show_folder").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb.get("show_audit_button").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb.get("show_system_summary").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        sb.get("show_context_window").and_then(JsonValue::as_bool),
        Some(true)
    );

    let (get_code, get_json) =
        run_ctl_cli_command(&["ctl", "settings", "get", "--socket", &sock_str])?;
    assert_eq!(get_code, Some(0));
    let sb_get = get_json
        .get("status_bar")
        .and_then(JsonValue::as_object)
        .ok_or("missing status_bar in settings get response")?;
    assert_eq!(sb_get, sb);

    Ok(())
}

#[test]
fn peer_euid_check_accepts_owner_and_rejects_mismatched_uids() {
    assert!(owo_mux_app::control_socket::check_peer_euid_match(501, 501).is_ok());
    assert!(owo_mux_app::control_socket::check_peer_euid_match(0, 501).is_err());
    assert!(owo_mux_app::control_socket::check_peer_euid_match(502, 501).is_err());
}

#[test]
fn cli_parses_custom_palettes_ambients_and_buddies_commands_and_rejects_invalid_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    let usage = cli_usage_text();
    assert!(usage.contains("owo-mux ctl palettes create"));
    assert!(usage.contains("owo-mux ctl ambients create"));
    assert!(usage.contains("owo-mux ctl buddies use"));

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "palettes".into(),
            "list".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListPalettes,
            socket_path: None,
        }
    );

    let created_palette = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "palettes".into(),
        "create".into(),
        "--id".into(),
        "sunset_coral".into(),
        "--label".into(),
        "Sunset Coral".into(),
        "--base".into(),
        "midnight".into(),
        "--color".into(),
        "accent_primary=#FF6B6B".into(),
        "--activate".into(),
    ])?;
    match created_palette {
        CliCommand::Ctl {
            command: ControlCommand::CreatePalette { palette, activate },
            socket_path: None,
        } => {
            assert_eq!(palette.id, "sunset_coral");
            assert_eq!(palette.label, "Sunset Coral");
            assert_eq!(palette.colors.accent_primary, 0xFF6B6B);
            assert!(activate);
        }
        other => return Err(format!("unexpected parsed palette command: {other:?}").into()),
    }

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "palettes".into(),
            "delete".into(),
            "sunset_coral".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::DeletePalette {
                id: "sunset_coral".into(),
            },
            socket_path: None,
        }
    );
    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "palettes".into(),
            "delete".into(),
            "midnight".into(),
        ]),
        Err(CliError::InvalidValue { flag: "<id>", .. })
    ));

    let ambient_json = r##"{"id":"neon_reef","label":"Neon Reef","gradient":[{"pos":0.0,"color":"#06131E"},{"pos":1.0,"color":"#0D3B4C"}],"layers":[{"kind":"wave","color":"#22D3EE","amplitude":0.4,"frequency":1.2,"speed":0.6,"opacity":0.5}]}"##;
    let created_ambient = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "ambients".into(),
        "create".into(),
        "--json".into(),
        ambient_json.into(),
        "--activate".into(),
    ])?;
    match created_ambient {
        CliCommand::Ctl {
            command: ControlCommand::CreateAmbient { spec, activate },
            socket_path: None,
        } => {
            assert_eq!(spec.id, "neon_reef");
            assert_eq!(spec.label, "Neon Reef");
            assert!(activate);
        }
        other => return Err(format!("unexpected parsed ambient command: {other:?}").into()),
    }

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ambients".into(),
            "list".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListAmbients,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ambients".into(),
            "delete".into(),
            "neon_reef".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::DeleteAmbient {
                id: "neon_reef".into(),
            },
            socket_path: None,
        }
    );

    let buddy_json = r##"{"id":"pixel_owl","label":"Pixel Owl","frames":{"idle":[{"format":"pixel_grid","palette":{".":null,"X":"#FBBF24"},"rows":["..","XX"]}]}}"##;
    let created_buddy = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "buddies".into(),
        "create".into(),
        "--json".into(),
        buddy_json.into(),
        "--apply-to-all".into(),
    ])?;
    match created_buddy {
        CliCommand::Ctl {
            command:
                ControlCommand::CreateBuddySprite {
                    id,
                    label,
                    apply_to_all,
                    ..
                },
            socket_path: None,
        } => {
            assert_eq!(id, "pixel_owl");
            assert_eq!(label.as_deref(), Some("Pixel Owl"));
            assert!(apply_to_all);
        }
        other => return Err(format!("unexpected parsed buddy command: {other:?}").into()),
    }

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "buddies".into(),
            "use".into(),
            "pixel_owl".into(),
            "--session".into(),
            "1".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::SetBuddySprite {
                session_id: SessionId::new(1),
                sprite: owo_mux_core::BuddySpriteCommand::CustomBuddy {
                    id: "pixel_owl".into(),
                },
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "buddies".into(),
            "use".into(),
            "pixel_owl".into(),
            "--all".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: Some(Some("pixel_owl".into())),
                apply_to_all: true,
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
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    assert!(matches!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "buddies".into(),
            "use".into(),
            "pixel_owl".into(),
        ]),
        Err(CliError::InvalidValue { .. })
    ));

    let settings_custom = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--theme".into(),
        "sunset_coral".into(),
        "--ambient-preset".into(),
        "neon_reef".into(),
        "--custom-buddy".into(),
        "none".into(),
    ])?;
    assert_eq!(
        settings_custom,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: Some("sunset_coral".into()),
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: Some(None),
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: None,
                ambient_preset: None,
                custom_ambient_id: Some("neon_reef".into()),
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: owo_mux_core::NotificationSettingsUpdate::default(),
                status_bar: owo_mux_core::StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    Ok(())
}

#[test]
fn ctl_custom_asset_commands_round_trip_over_unix_control_socket()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("ctl-custom-assets")?;
    let socket_path = dir.path().join("ctl.sock");
    let sock_str = socket_path.to_string_lossy().into_owned();
    let server = Arc::new(Mutex::new(SimControlServer::new_with_local_session()?));
    let _listener = spawn_sim_listener(socket_path, McpPolicy::default(), Arc::clone(&server))?;

    let (create_pal_code, create_pal_json) = run_ctl_cli_command(&[
        "ctl",
        "palettes",
        "create",
        "--id",
        "copper_dusk",
        "--label",
        "Copper Dusk",
        "--base",
        "midnight",
        "--color",
        "accent_primary=#F59E0B",
        "--activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(create_pal_code, Some(0));
    assert_eq!(
        create_pal_json
            .get("palette")
            .and_then(|p| p.get("id"))
            .and_then(JsonValue::as_str),
        Some("copper_dusk")
    );
    assert_eq!(
        create_pal_json
            .get("activated")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let (list_pal_code, list_pal_json) =
        run_ctl_cli_command(&["ctl", "palettes", "list", "--socket", &sock_str])?;
    assert_eq!(list_pal_code, Some(0));
    assert_eq!(
        list_pal_json
            .get("active_palette")
            .and_then(JsonValue::as_str),
        Some("copper_dusk")
    );
    assert_eq!(
        list_pal_json
            .get("active_is_custom")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let ambient_file = dir.path().join("reef.json");
    fs::write(
        &ambient_file,
        r##"{"id":"coral_reef","label":"Coral Reef","gradient":[{"pos":0.0,"color":"#061522"},{"pos":1.0,"color":"#0F4C5C"}],"layers":[{"kind":"wave","color":"#38BDF8","amplitude":0.3,"frequency":1.5,"speed":0.5,"opacity":0.4}]}"##,
    )?;
    let ambient_file_str = ambient_file.to_string_lossy().into_owned();
    let (create_amb_code, create_amb_json) = run_ctl_cli_command(&[
        "ctl",
        "ambients",
        "create",
        "--file",
        &ambient_file_str,
        "--activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(create_amb_code, Some(0));
    assert_eq!(
        create_amb_json
            .get("ambient")
            .and_then(|a| a.get("id"))
            .and_then(JsonValue::as_str),
        Some("coral_reef")
    );

    let (create_buddy_code, create_buddy_json) = run_ctl_cli_command(&[
        "ctl",
        "buddies",
        "create",
        "--json",
        r##"{"id":"tiny_bot","label":"Tiny Bot","frames":{"idle":[{"format":"pixel_grid","palette":{".":null,"X":"#38BDF8"},"rows":["XX","XX"]}]}}"##,
        "--apply-to-all",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(create_buddy_code, Some(0));
    assert_eq!(
        create_buddy_json
            .get("buddy")
            .and_then(|b| b.get("id"))
            .and_then(JsonValue::as_str),
        Some("tiny_bot")
    );

    let (list_buddy_code, list_buddy_json) =
        run_ctl_cli_command(&["ctl", "buddies", "list", "--socket", &sock_str])?;
    assert_eq!(list_buddy_code, Some(0));
    assert_eq!(
        list_buddy_json
            .get("active_workspace_buddy_id")
            .and_then(JsonValue::as_str),
        Some("tiny_bot")
    );

    let (del_pal_code, _) = run_ctl_cli_command(&[
        "ctl",
        "palettes",
        "delete",
        "copper_dusk",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(del_pal_code, Some(0));
    let (del_amb_code, _) = run_ctl_cli_command(&[
        "ctl",
        "ambients",
        "delete",
        "coral_reef",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(del_amb_code, Some(0));
    let (del_buddy_code, _) = run_ctl_cli_command(&[
        "ctl", "buddies", "delete", "tiny_bot", "--socket", &sock_str,
    ])?;
    assert_eq!(del_buddy_code, Some(0));

    Ok(())
}

#[test]
fn ctl_dispatch_and_launcher_support_custom_agent_profiles_and_neutral_usage() -> TestResult {
    let usage = cli_usage_text();
    assert!(!usage.contains("agy|claude|codex"));
    assert!(usage.contains("--agent <profile|cmd>"));

    let dir = ShortTempDir::new("custom-agent-dispatch")?;
    let socket_path = dir.path().join("control.sock");
    let sock_str = socket_path.to_string_lossy().into_owned();

    let mut server = SimControlServer::new_with_local_session()?;
    let registry = owo_mux_core::AgentRegistry::parse_toml(
        r#"
[agents.mybot]
command = "/usr/local/bin/mybot-cli"
prompt_args = ["--task", "{prompt}"]
scrub_env = ["MYBOT_SESSION"]
telemetry_keywords = ["mybot"]
"#,
    )?;
    server.set_agent_registry(registry);
    let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
    let make_ticket = |number: u64, title: &str| TicketRecord {
        id: repo.ticket_id(number),
        repository: repo.clone(),
        number,
        title: title.into(),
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
    };
    server.set_tickets(vec![
        make_ticket(155, "Agent-agnostic profiles"),
        make_ticket(156, "Launcher custom profile"),
    ]);

    let sim = Arc::new(Mutex::new(server));
    let _listener = spawn_sim_listener(socket_path, McpPolicy::default(), Arc::clone(&sim))?;

    let (dispatch_code, dispatch_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "dispatch",
        "owo-workshop/owo-mux#155",
        "--agent",
        "mybot",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(dispatch_code, Some(0));
    let dispatch_sid = SessionId::new(
        dispatch_json
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing dispatch session_id")?,
    );
    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        let cfg = guard
            .runtime()
            .session_backend()
            .spawn_config(dispatch_sid)
            .ok_or("missing spawn_config for dispatched mybot session")?;
        assert_eq!(cfg.program.as_deref(), Some("/usr/local/bin/mybot-cli"));
        assert_eq!(cfg.args.len(), 2);
        assert_eq!(cfg.args[0], "--task");
        assert!(cfg.args[1].contains("Agent-agnostic profiles"));
    }

    let (open_code, open_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "open",
        "owo-workshop/owo-mux#156",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(open_code, Some(0));
    assert_eq!(
        open_json.get("agent").and_then(JsonValue::as_str),
        Some("zsh")
    );

    let (sel_code, sel_json) = run_ctl_cli_command(&[
        "ctl",
        "tickets",
        "launcher",
        "select-agent",
        "mybot",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(sel_code, Some(0));
    assert_eq!(
        sel_json.get("agent").and_then(JsonValue::as_str),
        Some("mybot")
    );

    let (confirm_code, confirm_json) = run_ctl_cli_command(&[
        "ctl", "tickets", "launcher", "confirm", "--socket", &sock_str,
    ])?;
    assert_eq!(confirm_code, Some(0));
    let confirm_sid = SessionId::new(
        confirm_json
            .get("session_id")
            .and_then(JsonValue::as_u64)
            .ok_or("missing launcher confirm session_id")?,
    );
    {
        let guard = sim.lock().map_err(|_| "sim lock poisoned")?;
        let cfg = guard
            .runtime()
            .session_backend()
            .spawn_config(confirm_sid)
            .ok_or("missing spawn_config for launcher mybot session")?;
        assert_eq!(cfg.program.as_deref(), Some("/usr/local/bin/mybot-cli"));
        assert_eq!(cfg.args.len(), 2);
        assert_eq!(cfg.args[0], "--task");
        assert!(cfg.args[1].contains("Launcher custom profile"));
    }

    Ok(())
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

    let sim_for_pty = Arc::clone(&sim);
    let _pty_listener = UnixControlListener::bind_with_heartbeat_and_pty_pids(
        pty_sock.clone(),
        McpPolicy::default(),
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
        pty_client.execute_ctl(ControlCommand::ReadTerminal { session_id: None }),
        Err(ControlError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        pty_client.execute_ctl(ControlCommand::CreateSession {
            host_id: None,
            title: Some("blocked".into()),
            working_directory: None,
            program: None,
            args: Vec::new(),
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

    let pty_sock_str = pty_sock.to_string_lossy().into_owned();
    let (denied_code, denied_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "create",
        "--title",
        "child-blocked",
        "--no-activate",
        "--socket",
        &pty_sock_str,
    ])?;
    assert_ne!(denied_code, Some(0));
    assert_eq!(
        denied_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_str),
        Some("capability_denied")
    );

    let (ok_code, _ok_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "next-attention",
        "--no-activate",
        "--socket",
        &pty_sock_str,
    ])?;
    assert_eq!(ok_code, Some(0));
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
        McpPolicy::default(),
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
    let ext_sock_str = ext_sock.to_string_lossy().into_owned();
    let (ext_code, _ext_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "create",
        "--title",
        "helper-ok",
        "--no-activate",
        "--socket",
        &ext_sock_str,
    ])?;
    assert_eq!(ext_code, Some(0));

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
        McpPolicy::default(),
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

    let owo_bin = env!("CARGO_BIN_EXE_owo-mux");
    let (denied_exit, denied_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(101),
        owo_bin,
        &[
            "ctl",
            "sessions",
            "create",
            "--title",
            "from-pty",
            "--no-activate",
            "--socket",
            &sock_str,
        ],
    )?;
    assert_ne!(
        denied_exit,
        Some(0),
        "expected PTY child ctl sessions create to fail, output: {denied_out}"
    );
    assert!(
        denied_out.contains("capability_denied"),
        "expected capability_denied in PTY output, got: {denied_out}"
    );

    let (allowed_exit, allowed_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(102),
        owo_bin,
        &[
            "ctl",
            "sessions",
            "next-attention",
            "--no-activate",
            "--socket",
            &sock_str,
        ],
    )?;
    assert_eq!(
        allowed_exit,
        Some(0),
        "expected PTY child ctl sessions next-attention to succeed, output: {allowed_out}"
    );

    let (grandchild_exit, grandchild_out) = run_in_pty(
        &mut pty_backend,
        SessionId::new(103),
        "/bin/sh",
        &[
            "-c",
            "\"$1\" ctl send --text pwn --enter --socket \"$2\"",
            "sh",
            owo_bin,
            &sock_str,
        ],
    )?;
    assert_ne!(
        grandchild_exit,
        Some(0),
        "expected PTY grandchild ctl send to fail, output: {grandchild_out}"
    );
    assert!(
        grandchild_out.contains("capability_denied"),
        "expected capability_denied in PTY grandchild output, got: {grandchild_out}"
    );

    let (ext_code, _ext_json) = run_ctl_cli_command(&[
        "ctl",
        "sessions",
        "create",
        "--title",
        "from-external",
        "--no-activate",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(ext_code, Some(0));

    Ok(())
}

#[test]
fn ctl_settings_terminal_flags_and_json_parse_and_validate() -> TestResult {
    let usage = cli_usage_text();
    for needle in [
        "--terminal-font-family",
        "--terminal-line-height",
        "--terminal-ligatures",
        "--terminal-cursor-style",
        "--terminal-cursor-blink",
        "--terminal-cursor-opacity",
        "--terminal-cursor-color",
        "--terminal-cursor-text-color",
        "--terminal-palette",
        "--terminal-bg",
        "--terminal-fg",
        "--terminal-selection-bg",
        "--terminal-selection-fg",
        "--terminal-bold-is-bright",
        "--terminal-min-contrast",
        "--terminal-padding-x",
        "--terminal-padding-y",
        "--terminal-scrollback-bytes",
        "--terminal-scroll-multiplier",
        "--terminal-copy-on-select",
        "--terminal-option-as-alt",
        "--terminal-mouse-hide-while-typing",
        "--terminal-predictive-echo",
        "--terminal-clipboard-write",
        "--terminal-json",
        "--reset-terminal",
        "import-ghostty",
        "terminal-themes",
        "--tab",
    ] {
        assert!(usage.contains(needle), "cli_usage_text missing {needle}");
    }

    let parsed = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--reset-terminal".into(),
        "--terminal-font-family".into(),
        "JetBrains Mono".into(),
        "--terminal-font-size".into(),
        "15".into(),
        "--terminal-line-height".into(),
        "155".into(),
        "--terminal-ligatures".into(),
        "true".into(),
        "--terminal-cursor-style".into(),
        "bar".into(),
        "--terminal-cursor-blink".into(),
        "true".into(),
        "--terminal-cursor-opacity".into(),
        "80".into(),
        "--terminal-cursor-color".into(),
        "#F5E0DC".into(),
        "--terminal-cursor-text-color".into(),
        "#1E1E2E".into(),
        "--terminal-palette".into(),
        "catppuccin_mocha".into(),
        "--terminal-bg".into(),
        "#11121D".into(),
        "--terminal-fg".into(),
        "#CDD6F4".into(),
        "--terminal-selection-bg".into(),
        "#585B70".into(),
        "--terminal-selection-fg".into(),
        "#FFFFFF".into(),
        "--terminal-bold-is-bright".into(),
        "true".into(),
        "--terminal-min-contrast".into(),
        "4.5".into(),
        "--terminal-padding-x".into(),
        "12".into(),
        "--terminal-padding-y".into(),
        "14".into(),
        "--terminal-scrollback-bytes".into(),
        "20971520".into(),
        "--terminal-scroll-multiplier".into(),
        "4".into(),
        "--terminal-copy-on-select".into(),
        "true".into(),
        "--terminal-option-as-alt".into(),
        "false".into(),
        "--terminal-mouse-hide-while-typing".into(),
        "true".into(),
        "--terminal-predictive-echo".into(),
        "true".into(),
        "--terminal-clipboard-write".into(),
        "deny".into(),
    ])?;

    let expected_terminal = TerminalSettingsUpdate {
        font_family: Some("JetBrains Mono".into()),
        font_size_px: None,
        line_height_percent: Some(155),
        font_ligatures: Some(true),
        font_features: None,
        ansi_palette_preset: Some(TerminalPalettePreset::CatppuccinMocha),
        clear_ansi_palette_overrides: false,
        ansi_palette_overrides: [None; 16],
        background_color: Some(Some(0x11121D)),
        foreground_color: Some(Some(0xCDD6F4)),
        selection_background: Some(Some(0x585B70)),
        selection_foreground: Some(Some(0xFFFFFF)),
        bold_is_bright: Some(true),
        minimum_contrast_tenths: Some(45),
        cursor_style: Some(TerminalCursorStyle::Bar),
        cursor_blink: Some(Some(true)),
        cursor_opacity_percent: Some(80),
        cursor_color: Some(Some(0xF5E0DC)),
        cursor_text_color: Some(Some(0x1E1E2E)),
        padding_x_px: Some(12),
        padding_y_px: Some(14),
        scrollback_limit_bytes: Some(20_971_520),
        mouse_scroll_multiplier: Some(4),
        copy_on_select: Some(true),
        macos_option_as_alt: Some(false),
        mouse_hide_while_typing: Some(true),
        clipboard_write_policy: Some(TerminalClipboardWritePolicy::Deny),
        clipboard_paste_protection: None,
        predictive_echo: Some(true),
    };

    assert_eq!(
        parsed,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: None,
                apply_to_all: false,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: Some(15),
                ambient_visible: None,
                ambient_preset: None,
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: NotificationSettingsUpdate::default(),
                status_bar: StatusBarSettingsUpdate::default(),
                terminal: Box::new(expected_terminal),
                reset_terminal_defaults: true,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    let reset_only = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--reset-terminal".into(),
    ])?;
    assert!(matches!(
        reset_only,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                reset_terminal_defaults: true,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
                ..
            },
            ..
        }
    ));

    let clear_overrides = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--terminal-cursor-blink".into(),
        "default".into(),
        "--terminal-bg".into(),
        "default".into(),
    ])?;
    match clear_overrides {
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings { terminal, .. },
            ..
        } => {
            assert_eq!(terminal.cursor_blink, Some(None));
            assert_eq!(terminal.background_color, Some(None));
        }
        other => return Err(format!("unexpected command: {other:?}").into()),
    }

    let json_parsed = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--terminal-json".into(),
        r##"{"font_family":"Iosevka","font_size_px":14,"ansi_palette_overrides":{"0":"#101010"}}"##
            .into(),
    ])?;
    match json_parsed {
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings { terminal, .. },
            ..
        } => {
            assert_eq!(terminal.font_family.as_deref(), Some("Iosevka"));
            assert_eq!(terminal.font_size_px, Some(14));
            assert_eq!(terminal.ansi_palette_overrides[0], Some(Some(0x101010)));
        }
        other => return Err(format!("unexpected command: {other:?}").into()),
    }

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "terminal-themes".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ListTerminalThemes,
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "import-ghostty".into(),
            "--path".into(),
            "/Users/example/.config/ghostty/config".into(),
            "--dry-run".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ImportGhosttyConfig {
                path: Some("/Users/example/.config/ghostty/config".into()),
                content: None,
                dry_run: true,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "settings".into(),
            "import-ghostty".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::ImportGhosttyConfig {
                path: None,
                content: None,
                dry_run: false,
            },
            socket_path: None,
        }
    );

    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "settings".into(),
            "open".into(),
            "--tab".into(),
            "terminal".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::Settings {
                    open: true,
                    tab: Some(SettingsTab::Terminal),
                },
            },
            socket_path: None,
        }
    );

    for invalid_argv in [
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-font-size",
            "16",
            "--terminal-json",
            r#"{"font_size_px":14}"#,
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-palette",
            "nord",
            "--terminal-json",
            r#"{"ansi_palette_preset":"dracula"}"#,
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-line-height",
            "99",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-cursor-opacity",
            "101",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-min-contrast",
            "0.5",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-min-contrast",
            "22.0",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-padding-x",
            "49",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-scroll-multiplier",
            "11",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-scrollback-bytes",
            "104857601",
        ],
        vec![
            "owo-mux",
            "ctl",
            "settings",
            "set",
            "--terminal-json",
            r#"{"unknown_field":true}"#,
        ],
        vec![
            "owo-mux", "ctl", "ui", "settings", "close", "--tab", "terminal",
        ],
        vec!["owo-mux", "ctl", "ui", "settings", "open", "--tab", "bogus"],
    ] {
        let args: Vec<String> = invalid_argv.into_iter().map(String::from).collect();
        assert!(
            matches!(
                parse_cli_args(args.clone()),
                Err(CliError::InvalidValue { .. })
            ),
            "expected InvalidValue for {args:?}"
        );
    }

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

    let set_cmd = match parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--terminal-font-family".into(),
        "Fira Code".into(),
        "--terminal-palette".into(),
        "tokyo_night".into(),
        "--terminal-cursor-style".into(),
        "underline".into(),
    ])? {
        CliCommand::Ctl { command, .. } => command,
        other => return Err(format!("unexpected parsed command: {other:?}").into()),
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
        dry_run: false,
    });
    assert!(matches!(symlink_res, Err(ControlError::ExecutionFailed(_))));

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
fn ctl_ui_open_and_close_parse_strict_surface_allowlist() -> TestResult {
    for surface in owo_mux_core::OwOUiSurface::ALL {
        let with_flag = parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "open".into(),
            "--surface".into(),
            surface.as_str().into(),
        ])?;
        assert_eq!(
            with_flag,
            CliCommand::Ctl {
                command: ControlCommand::OpenUiSurface {
                    target: owo_mux_core::OwOUiWebViewTarget::new(surface, None)?,
                },
                socket_path: None,
            }
        );

        let with_positional = parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "open".into(),
            surface.as_str().into(),
        ])?;
        assert_eq!(
            with_positional,
            CliCommand::Ctl {
                command: ControlCommand::OpenUiSurface {
                    target: owo_mux_core::OwOUiWebViewTarget::new(surface, None)?,
                },
                socket_path: None,
            }
        );
    }

    let cli = |args: &[&str]| {
        parse_cli_args(
            ["owo-mux", "ctl", "ui", "open"]
                .iter()
                .chain(args)
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>(),
        )
    };
    let print_jobs = CliCommand::Ctl {
        command: ControlCommand::OpenUiSurface {
            target: owo_mux_core::OwOUiWebViewTarget::new(
                owo_mux_core::OwOUiSurface::Print,
                Some("jobs"),
            )?,
        },
        socket_path: None,
    };
    assert_eq!(cli(&["--surface", "print", "--path", "jobs"])?, print_jobs);
    assert_eq!(cli(&["--path", "jobs", "print"])?, print_jobs);

    let macros_setup = CliCommand::Ctl {
        command: ControlCommand::OpenUiSurface {
            target: owo_mux_core::OwOUiWebViewTarget::new(
                owo_mux_core::OwOUiSurface::Macros,
                Some("setup"),
            )?,
        },
        socket_path: None,
    };
    assert_eq!(
        cli(&["--surface", "macros", "--path", "setup"])?,
        macros_setup
    );
    assert_eq!(cli(&["macros", "--path", "setup"])?, macros_setup);

    let maker_dfm = CliCommand::Ctl {
        command: ControlCommand::OpenUiSurface {
            target: owo_mux_core::OwOUiWebViewTarget::new(
                owo_mux_core::OwOUiSurface::Maker,
                Some("dfm"),
            )?,
        },
        socket_path: None,
    };
    assert_eq!(cli(&["--surface", "maker", "--path", "dfm"])?, maker_dfm);
    assert_eq!(cli(&["maker", "--path", "dfm"])?, maker_dfm);

    for bad in [
        &["--surface", "print", "--path", "../etc"][..],
        &["--surface", "print", "--path", "/jobs"],
        &["--surface", "print", "--path", "https://evil.example"],
        &["--surface", "print", "--path", "a", "--path", "b"],
        &["--surface", "bogus", "--path", "jobs"],
        &["--surface", "studio"],
    ] {
        assert!(cli(bad).is_err(), "accepted {bad:?}");
    }

    let closed = parse_cli_args(["owo-mux".into(), "ctl".into(), "ui".into(), "close".into()])?;
    assert_eq!(
        closed,
        CliCommand::Ctl {
            command: ControlCommand::CloseCenterView,
            socket_path: None,
        }
    );

    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "ui".into(),
            "open".into(),
            "--surface".into(),
            "https://evil.example".into(),
        ])
        .is_err()
    );
    assert!(parse_cli_args(["owo-mux".into(), "ctl".into(), "ui".into(), "open".into(),]).is_err());

    Ok(())
}

#[test]
fn cli_settings_update_and_set_debug_mode_parity_and_validation() -> TestResult {
    let update_true = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "update".into(),
        "--debug-mode".into(),
        "true".into(),
    ])?;
    assert_eq!(
        update_true,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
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
                debug_mode: Some(true),
                notifications: NotificationSettingsUpdate::default(),
                status_bar: StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path: None,
        }
    );

    let set_false = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "set".into(),
        "--debug-mode=false".into(),
    ])?;
    assert!(matches!(
        set_false,
        CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                debug_mode: Some(false),
                ..
            },
            ..
        }
    ));

    let duplicate = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "update".into(),
        "--debug-mode".into(),
        "true".into(),
        "--debug-mode".into(),
        "false".into(),
    ]);
    assert!(matches!(
        duplicate,
        Err(CliError::InvalidValue {
            flag: "--debug-mode",
            ..
        })
    ));

    let invalid = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "settings".into(),
        "update".into(),
        "--debug-mode".into(),
        "maybe".into(),
    ]);
    assert!(matches!(
        invalid,
        Err(CliError::InvalidValue {
            flag: "--debug-mode",
            ..
        })
    ));

    Ok(())
}

#[test]
fn cli_debug_hud_and_bench_commands_parse_and_validate() -> TestResult {
    let toggle = parse_cli_args(["owo-mux".into(), "ctl".into(), "debug".into(), "hud".into()])?;
    assert_eq!(
        toggle,
        CliCommand::Ctl {
            command: ControlCommand::ToggleDebugHud { open: None },
            socket_path: None,
        }
    );

    let open_true = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "debug".into(),
        "hud".into(),
        "--open".into(),
        "true".into(),
    ])?;
    assert_eq!(
        open_true,
        CliCommand::Ctl {
            command: ControlCommand::ToggleDebugHud { open: Some(true) },
            socket_path: None,
        }
    );

    let open_false = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "debug".into(),
        "hud".into(),
        "--open=false".into(),
    ])?;
    assert_eq!(
        open_false,
        CliCommand::Ctl {
            command: ControlCommand::ToggleDebugHud { open: Some(false) },
            socket_path: None,
        }
    );

    let bench = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "debug".into(),
        "bench".into(),
    ])?;
    assert_eq!(
        bench,
        CliCommand::Ctl {
            command: ControlCommand::RunDebugBenchmark,
            socket_path: None,
        }
    );

    let ui_hud = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "ui".into(),
        "debug-hud".into(),
        "open".into(),
    ])?;
    assert_eq!(
        ui_hud,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::DebugHud { open: true },
            },
            socket_path: None,
        }
    );

    let dup = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "debug".into(),
        "hud".into(),
        "--open".into(),
        "true".into(),
        "--open".into(),
        "false".into(),
    ]);
    assert!(matches!(
        dup,
        Err(CliError::InvalidValue { flag: "--open", .. })
    ));

    Ok(())
}

#[test]
fn ctl_session_external_app_flags_and_borderless_fullscreen_parse_strictly() -> TestResult {
    let reg = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "register-app".into(),
        "--title".into(),
        "Render Monitor".into(),
        "--bundle-id".into(),
        "com.example.render".into(),
        "--app-name".into(),
        "Render Monitor".into(),
        "--pid".into(),
        "4242".into(),
        "--folder".into(),
        "Companions".into(),
    ])?;
    assert_eq!(
        reg,
        CliCommand::Ctl {
            command: ControlCommand::RegisterExternalAppSession {
                title: "Render Monitor".into(),
                bundle_id: Some("com.example.render".into()),
                app_name: Some("Render Monitor".into()),
                pid: Some(4242),
                surface: None,
                folder: Some("Companions".into()),
                adopt_session_id: None,
            },
            socket_path: None,
        }
    );

    let set_status = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "set-status".into(),
        "--id".into(),
        "2".into(),
        "--status".into(),
        "needs_attention".into(),
        "--subtitle".into(),
        "Waiting for input".into(),
    ])?;
    assert_eq!(
        set_status,
        CliCommand::Ctl {
            command: ControlCommand::SetSessionStatus {
                session_id: SessionId::new(2),
                status: SessionStatus::NeedsAttention,
                subtitle: Some("Waiting for input".into()),
            },
            socket_path: None,
        }
    );

    let clear_subtitle = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "sessions".into(),
        "set-status".into(),
        "--id".into(),
        "2".into(),
        "--status".into(),
        "error".into(),
        "--subtitle".into(),
        "".into(),
    ])?;
    assert_eq!(
        clear_subtitle,
        CliCommand::Ctl {
            command: ControlCommand::SetSessionStatus {
                session_id: SessionId::new(2),
                status: SessionStatus::Error,
                subtitle: Some(String::new()),
            },
            socket_path: None,
        }
    );

    let rect = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "stage-rect".into(),
        "--id".into(),
        "2".into(),
    ])?;
    assert_eq!(
        rect,
        CliCommand::Ctl {
            command: ControlCommand::GetSessionStageRect {
                session_id: SessionId::new(2),
            },
            socket_path: None,
        }
    );

    let watch = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "watch-stage".into(),
        "--id".into(),
        "2".into(),
    ])?;
    assert_eq!(
        watch,
        CliCommand::WatchStage {
            session_id: SessionId::new(2),
            socket_path: None,
        }
    );

    let borderless = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "ui".into(),
        "borderless-fullscreen".into(),
        "toggle".into(),
    ])?;
    assert_eq!(
        borderless,
        CliCommand::Ctl {
            command: ControlCommand::NavigateUi {
                target: UiNavigationTarget::BorderlessFullScreen { enabled: None },
            },
            socket_path: None,
        }
    );

    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "register-app".into(),
            "--title".into(),
            "Missing Target".into(),
        ])
        .is_err()
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "register-app".into(),
            "--title".into(),
            "Bad Target".into(),
            "--bundle-id".into(),
            "com.example;evil".into(),
        ])
        .is_err()
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "register-app".into(),
            "--title".into(),
            "Zero Pid".into(),
            "--pid".into(),
            "0".into(),
        ])
        .is_err()
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "set-status".into(),
            "--id".into(),
            "2".into(),
            "--status".into(),
            "bogus".into(),
        ])
        .is_err()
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
fn ctl_app_cli_parsing_and_socket_round_trip() -> TestResult {
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "app".into(), "list".into()])?,
        CliCommand::Ctl {
            command: ControlCommand::ListConfiguredApps,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args(["owo-mux".into(), "ctl".into(), "apps".into(), "list".into()])?,
        CliCommand::Ctl {
            command: ControlCommand::ListConfiguredApps,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "app".into(),
            "launch".into(),
            "--id".into(),
            "sample_viewer".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::LaunchConfiguredApp {
                app_id: "sample_viewer".into(),
            },
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "apps".into(),
            "launch".into(),
            "sample_viewer".into(),
        ])?,
        CliCommand::Ctl {
            command: ControlCommand::LaunchConfiguredApp {
                app_id: "sample_viewer".into(),
            },
            socket_path: None,
        }
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "app".into(),
            "launch".into(),
            "--id".into(),
            "Bad/Slug".into(),
        ])
        .is_err()
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "app".into(),
            "launch".into(),
        ])
        .is_err()
    );

    let temp = ShortTempDir::new("apps324")?;
    let sock_path = temp.path().join("control.sock");
    let sock_str = sock_path.to_string_lossy().to_string();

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
    let _listener = spawn_sim_listener(sock_path, McpPolicy::default(), Arc::clone(&sim))?;

    let (list_code, list_json) =
        run_ctl_cli_command(&["ctl", "app", "list", "--socket", &sock_str])?;
    assert_eq!(list_code, Some(0));
    let listed = list_json
        .get("apps")
        .and_then(JsonValue::as_array)
        .ok_or("missing apps array")?;
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].get("id").and_then(JsonValue::as_str),
        Some("sample_viewer")
    );

    let (launch_code, launch_json) = run_ctl_cli_command(&[
        "ctl",
        "app",
        "launch",
        "--id",
        "sample_viewer",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(launch_code, Some(0));
    assert_eq!(
        launch_json.get("launched").and_then(JsonValue::as_bool),
        Some(true)
    );
    let session_id = launch_json
        .get("session_id")
        .and_then(JsonValue::as_u64)
        .ok_or("missing session_id")?;

    let (focus_code, focus_json) = run_ctl_cli_command(&[
        "ctl",
        "apps",
        "launch",
        "sample_viewer",
        "--socket",
        &sock_str,
    ])?;
    assert_eq!(focus_code, Some(0));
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
fn adopt_and_release_app_cli_parsing_and_live_socket_peer_ownership() -> TestResult {
    use owo_mux_core::ActivePtyPidSnapshot;
    use std::collections::HashMap;

    let adopt_parsed = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "register-app".into(),
        "--title".into(),
        "Docked Tool".into(),
        "--bundle-id".into(),
        "com.example.docked".into(),
        "--app-name".into(),
        "Docked Tool".into(),
        "--pid".into(),
        "5150".into(),
        "--adopt-session".into(),
        "3".into(),
    ])?;
    assert_eq!(
        adopt_parsed,
        CliCommand::Ctl {
            command: ControlCommand::RegisterExternalAppSession {
                title: "Docked Tool".into(),
                bundle_id: Some("com.example.docked".into()),
                app_name: Some("Docked Tool".into()),
                pid: Some(5150),
                surface: None,
                folder: None,
                adopt_session_id: Some(SessionId::new(3)),
            },
            socket_path: None,
        }
    );

    let release_singular = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "session".into(),
        "release-app".into(),
        "--id".into(),
        "3".into(),
    ])?;
    assert_eq!(
        release_singular,
        CliCommand::Ctl {
            command: ControlCommand::ReleaseExternalAppSession {
                session_id: SessionId::new(3),
            },
            socket_path: None,
        }
    );

    let release_plural = parse_cli_args([
        "owo-mux".into(),
        "ctl".into(),
        "sessions".into(),
        "release-app".into(),
        "--id".into(),
        "3".into(),
    ])?;
    assert_eq!(release_plural, release_singular);

    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "register-app".into(),
            "--title".into(),
            "Bad Adopt".into(),
            "--pid".into(),
            "10".into(),
            "--adopt-session".into(),
            "0".into(),
        ])
        .is_err()
    );
    assert!(
        parse_cli_args([
            "owo-mux".into(),
            "ctl".into(),
            "session".into(),
            "release-app".into(),
        ])
        .is_err()
    );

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
        McpPolicy::default(),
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

fn ctl_command(args: &[&str]) -> Result<ControlCommand, Box<dyn std::error::Error>> {
    let argv = std::iter::once("owo-mux")
        .chain(std::iter::once("ctl"))
        .chain(args.iter().copied())
        .map(str::to_string);
    match parse_cli_args(argv)? {
        CliCommand::Ctl { command, .. } => Ok(command),
        other => Err(format!("expected ctl command, got {other:?}").into()),
    }
}

fn tool_command(tool: &str, raw_json: &str) -> Result<ControlCommand, Box<dyn std::error::Error>> {
    Ok(ControlCommand::from_tool_call(
        tool,
        &parse_json(raw_json)?,
    )?)
}

#[test]
fn ctl_cli_covers_gpui_only_settings_hosts_and_addons() -> TestResult {
    assert_eq!(
        ctl_command(&[
            "settings",
            "set",
            "--speak-tab-mode",
            "hidden",
            "--control-tile-hidden",
            "true",
            "--local-buddy-pack",
            "retro",
        ])?,
        tool_command(
            "update_settings",
            r#"{"speak_tab_mode":"hidden","control_tile_hidden":true,"local_buddy_pack":"retro"}"#,
        )?
    );
    assert!(ctl_command(&["settings", "set", "--speak-tab-mode", "sometimes"]).is_err());
    assert!(ctl_command(&["settings", "set", "--local-buddy-pack", "../packs"]).is_err());

    assert_eq!(
        ctl_command(&[
            "hosts",
            "add",
            "devbox",
            "--ssh",
            "me@devbox.lan",
            "--label",
            "Dev Box",
            "--tmux-session",
            "owo",
            "--cwd",
            "~/src",
        ])?,
        tool_command(
            "add_remote_host",
            r#"{"host_id":"devbox","ssh_alias":"me@devbox.lan","label":"Dev Box","tmux_session":"owo","default_working_directory":"~/src"}"#,
        )?
    );
    assert!(ctl_command(&["hosts", "add", "devbox"]).is_err());
    assert!(ctl_command(&["hosts", "add", "devbox", "--ssh", "x;reboot"]).is_err());
    assert_eq!(
        ctl_command(&["hosts", "remove", "devbox", "--yes"])?,
        tool_command(
            "remove_remote_host",
            r#"{"host_id":"devbox","confirm":true}"#
        )?
    );
    assert!(ctl_command(&["hosts", "remove", "devbox"]).is_err());

    assert_eq!(
        ctl_command(&["addons", "install", "speak"])?,
        tool_command("manage_addon", r#"{"addon":"speak","action":"install"}"#)?
    );
    assert_eq!(
        ctl_command(&["addons", "uninstall", "control", "--yes"])?,
        tool_command(
            "manage_addon",
            r#"{"addon":"control","action":"uninstall","confirm":true}"#,
        )?
    );
    assert!(ctl_command(&["addons", "uninstall", "control"]).is_err());
    assert!(ctl_command(&["addons", "install", "rm -rf"]).is_err());

    let usage = cli_usage_text();
    for expected in [
        "owo-mux ctl hosts add",
        "owo-mux ctl hosts remove <id> --yes",
        "owo-mux ctl addons (install | uninstall)",
        "--speak-tab-mode",
        "--control-tile-hidden",
        "--local-buddy-pack",
    ] {
        assert!(usage.contains(expected), "usage missing {expected}");
    }
    Ok(())
}

#[test]
fn ctl_hosts_add_rejects_yes_flag_as_unknown_argument() {
    assert!(matches!(
        parse_cli_args(
            [
                "owo-mux", "ctl", "hosts", "add", "devbox", "--ssh", "devbox", "--yes"
            ]
            .map(str::to_string)
        ),
        Err(CliError::UnknownArgument { .. })
    ));
}

#[test]
fn ctl_session_register_app_surface_parses_and_enforces_mutual_exclusion() -> TestResult {
    use owo_mux_core::{OwOUiSurface, OwOUiWebViewTarget};

    let bare = parse_cli_args(
        [
            "owo-mux",
            "ctl",
            "session",
            "register-app",
            "--title",
            "Print Queue",
            "--surface",
            "print",
            "--folder",
            "Printers",
        ]
        .map(str::to_string),
    )?;
    assert_eq!(
        bare,
        CliCommand::Ctl {
            command: ControlCommand::RegisterExternalAppSession {
                title: "Print Queue".into(),
                bundle_id: None,
                app_name: None,
                pid: None,
                surface: Some(OwOUiWebViewTarget::new(OwOUiSurface::Print, None)?),
                folder: Some("Printers".into()),
                adopt_session_id: None,
            },
            socket_path: None,
        }
    );

    let with_path = parse_cli_args(
        [
            "owo-mux",
            "ctl",
            "session",
            "register-app",
            "--title",
            "Bambu X1C",
            "--surface",
            "print/jobs/queue_1",
        ]
        .map(str::to_string),
    )?;
    assert_eq!(
        with_path,
        CliCommand::Ctl {
            command: ControlCommand::RegisterExternalAppSession {
                title: "Bambu X1C".into(),
                bundle_id: None,
                app_name: None,
                pid: None,
                surface: Some(OwOUiWebViewTarget::new(
                    OwOUiSurface::Print,
                    Some("jobs/queue_1")
                )?),
                folder: None,
                adopt_session_id: None,
            },
            socket_path: None,
        }
    );

    for bad_args in [
        vec!["--title", "Bad", "--surface", "unknown"],
        vec!["--title", "Bad", "--surface", "print/"],
        vec!["--title", "Bad", "--surface", "print/../secret"],
        vec!["--title", "Bad", "--surface", "print", "--surface", "mux"],
        vec!["--title", "Bad", "--surface", "print", "--pid", "4242"],
        vec![
            "--title",
            "Bad",
            "--surface",
            "print",
            "--bundle-id",
            "com.example.tool",
        ],
        vec!["--title", "Bad", "--surface", "print", "--app-name", "Tool"],
    ] {
        let mut argv = vec![
            "owo-mux".to_string(),
            "ctl".to_string(),
            "session".to_string(),
            "register-app".to_string(),
        ];
        argv.extend(bad_args.into_iter().map(str::to_string));
        assert!(
            parse_cli_args(argv.clone()).is_err(),
            "expected error for {argv:?}"
        );
    }

    Ok(())
}

#[test]
fn control_socket_enforces_0700_owo_and_mux_dirs_0600_socket_and_1_release_client_fallback()
-> TestResult {
    use owo_mux_app::control_socket::probe_control_socket_health_with_fallback;
    use owo_mux_core::{
        HealthStatus, default_app_control_socket_path, legacy_app_control_socket_path,
    };

    let home = PathBuf::from(format!("/tmp/om-m-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let canonical_sock = default_app_control_socket_path(&home);
    let legacy_sock = legacy_app_control_socket_path(&home);

    let legacy_listener =
        UnixControlListener::bind(legacy_sock.clone(), McpPolicy::default(), |_command| {
            Ok(JsonValue::String("from-legacy".into()))
        })?;

    let health_fallback =
        probe_control_socket_health_with_fallback(&canonical_sock, Some(&legacy_sock));
    assert_eq!(health_fallback.status, HealthStatus::Ok);
    assert_eq!(
        health_fallback.socket_path,
        legacy_sock.display().to_string()
    );

    let mut fallback_client =
        UnixControlClient::with_fallback(canonical_sock.clone(), Some(legacy_sock.clone()));
    let ctl_reply = fallback_client.execute_ctl(ControlCommand::GetState)?;
    assert_eq!(ctl_reply, JsonValue::String("from-legacy".into()));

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

    let health_canonical =
        probe_control_socket_health_with_fallback(&canonical_sock, Some(&legacy_sock));
    assert_eq!(health_canonical.status, HealthStatus::Ok);
    assert_eq!(
        health_canonical.socket_path,
        canonical_sock.display().to_string()
    );
    let ctl_canonical = fallback_client.execute_ctl(ControlCommand::GetState)?;
    assert_eq!(ctl_canonical, JsonValue::String("from-canonical".into()));

    drop(canonical_listener);
    drop(legacy_listener);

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
        McpPolicy::default(),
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
    assert_eq!(
        staged_ids.lock().map_err(|_| "poisoned")?.len(),
        1
    );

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
