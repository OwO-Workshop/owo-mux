use std::collections::BTreeMap;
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

use code_buddy_app::control_socket::{
    CliCommand, CliError, UnixControlClient, UnixControlListener, parse_cli_args,
    probe_control_socket_health, probe_control_socket_health_with_timeout,
};
use code_buddy_core::{
    ControlCommand, ControlError, ControlServer, DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    HealthStatus, JSONRPC_CAPABILITY_DENIED, JSONRPC_PARSE_ERROR, JsonValue, McpPolicy, PanelSlot,
    RepoSlug, SessionId, SimControlServer, TicketRecord, UiHeartbeat, current_epoch_ms,
    handle_control_socket_line, parse_json,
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
    let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;
    Ok(TicketRecord {
        id: repo.ticket_id(number),
        repository: repo,
        number,
        title: title.into(),
        url: format!("https://github.com/constdecimalserrno/code-buddy/issues/{number}"),
        body: "Part of #10".into(),
        labels: vec!["ready-for-agent".into()],
        assignees: Vec::new(),
        is_open: true,
        parent_number: Some(10),
        sub_issue_total: 0,
        sub_issue_completed: 0,
        open_blocker_count: 0,
        blocked_by_numbers: Vec::new(),
    })
}

fn run_mcp_cli_session(
    args: &[&str],
    requests: &[&str],
) -> Result<Vec<JsonValue>, Box<dyn std::error::Error>> {
    let bin = env!("CARGO_BIN_EXE_code-buddy");
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
        return Err(format!("code-buddy mcp exited with {:?}: {stderr}", output.status).into());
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
        parse_cli_args(["code-buddy".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        }
    );
    // macOS LaunchServices passes `-psn_0_<digits>` when launching `.app` bundles from Finder/Dock.
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "-psn_0_123456".into()])?,
        CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        }
    );
    assert_eq!(
        parse_cli_args([
            "code-buddy".into(),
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
            "code-buddy".into(),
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
        parse_cli_args(["code-buddy".into(), "--help".into()])?,
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "--bogus".into()]),
        Err(CliError::UnknownArgument {
            command: "code-buddy",
            argument: "--bogus".into(),
        })
    );
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "mcp".into(), "--bogus".into()]),
        Err(CliError::UnknownArgument {
            command: "code-buddy mcp",
            argument: "--bogus".into(),
        })
    );
    assert_eq!(
        parse_cli_args([
            "code-buddy".into(),
            "mcp".into(),
            "--socket".into(),
            "--allow-orchestrate".into(),
        ]),
        Err(CliError::MissingValue("--socket"))
    );
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "health".into()])?,
        CliCommand::Health { socket_path: None }
    );
    assert_eq!(
        parse_cli_args([
            "code-buddy".into(),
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
            "code-buddy".into(),
            "health".into(),
            "--socket=/tmp/cb.sock".into()
        ])?,
        CliCommand::Health {
            socket_path: Some(PathBuf::from("/tmp/cb.sock")),
        }
    );
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "health".into(), "--help".into()])?,
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["code-buddy".into(), "health".into(), "--socket".into()]),
        Err(CliError::MissingValue("--socket"))
    );
    assert_eq!(
        parse_cli_args([
            "code-buddy".into(),
            "health".into(),
            "--allow-orchestrate".into(),
        ]),
        Err(CliError::UnknownArgument {
            command: "code-buddy health",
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

    // Pre-create a stale dead socket file on disk.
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

        // Second bind against a LIVE listener must fail with AlreadyListening and leave live socket intact.
        let second =
            spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim));
        assert!(matches!(second, Err(ControlError::AlreadyListening { .. })));

        // Live listener still serves requests cleanly.
        let mut client = UnixControlClient::new(socket_path.clone());
        let panels = client.execute(ControlCommand::ListPanels)?;
        assert_eq!(
            panels
                .get("panels")
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(5)
        );
    }

    // Socket file is cleanly unlinked when listener drops.
    assert!(!socket_path.exists());

    // Non-socket file at socket_path must be rejected as UnsafeSocketPath (never clobbered).
    fs::write(&socket_path, b"not a socket")?;
    let unsafe_bind =
        spawn_sim_listener(socket_path.clone(), McpPolicy::default(), Arc::clone(&sim));
    assert!(matches!(
        unsafe_bind,
        Err(ControlError::UnsafeSocketPath { .. })
    ));
    assert_eq!(fs::read(&socket_path)?, b"not a socket");
    fs::remove_file(&socket_path)?;

    // Symlink at socket_path must be rejected as UnsafeSocketPath (prevents symlink clobber).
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
fn code_buddy_mcp_stdio_binary_enforces_two_tier_boundary_and_opt_in_paths() -> TestResult {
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

    // Missing explicit `--config` must fail fast with nonzero exit code (`PROG-075`).
    let missing_cfg = dir.path().join("does-not-exist.toml");
    let mut bad_cfg_cmd = Command::new(env!("CARGO_BIN_EXE_code-buddy"));
    bad_cfg_cmd
        .args(["mcp", "--config", &missing_cfg.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let bad_cfg_out = spawn_command_guarded(&mut bad_cfg_cmd)?.wait_with_output()?;
    assert!(!bad_cfg_out.status.success());

    // 1. Default mode: customize + read succeed, orchestrate fails closed.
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
                r#"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{"name":"set_buddy_species","arguments":{"session_id":1,"species":"lil_coach"}}}"#,
                r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_tickets","arguments":{}}}"#,
                r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"send_keys","arguments":{"session_id":1,"text":"blocked","enter":true}}}"#,
                r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"create_session","arguments":{"title":"blocked"}}}"#,
                r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"dispatch_ticket","arguments":{"ticket_id":"constdecimalserrno/code-buddy#18"}}}"#,
                // Malformed JSON line must emit -32700 without killing the stdio loop.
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
            Some(14)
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

        // Defense-in-depth: client passes --allow-orchestrate while server is still default -> still rejected!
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

    // 2. Explicit opt-in via `--allow-orchestrate` CLI flag: dispatch_ticket + send_keys succeed.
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
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"dispatch_ticket","arguments":{"ticket_id":"constdecimalserrno/code-buddy#18","host_id":"mbp","agent":"claude"}}}"#,
            ],
        )?;
        assert_eq!(
            responses[0]
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(JsonValue::as_array)
                .map(<[_]>::len),
            Some(17)
        );
        assert_eq!(
            responses[1]
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    // 3. Explicit opt-in via config.toml (`[mcp] allow_orchestrate = true` + `socket_path`).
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
            Some(17)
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_code-buddy"));
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if clear_home {
        cmd.env_remove("HOME").env_remove("XDG_CONFIG_HOME");
    }
    let output = spawn_command_guarded(&mut cmd)?.wait_with_output()?;
    let stdout = String::from_utf8(output.stdout)?;
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "code-buddy health must emit JSON on stdout (stderr: {})",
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

    // Heartbeat starts fresh with a 5 s stall threshold.
    let heartbeat = Arc::new(UiHeartbeat::new(
        Some(current_epoch_ms()),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    ));

    // Dispatcher simulates a wedged GPUI main thread by blocking until released.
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

    // Wedge a `tools/call` client inside the dispatcher.
    let blocked_sock = socket_path.clone();
    let blocked_client = thread::spawn(move || {
        let mut client = UnixControlClient::new(blocked_sock);
        let _ = client.execute(ControlCommand::Activate);
    });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "blocked client did not enter dispatcher")?;

    // In-process probe must complete immediately while the dispatcher is still wedged.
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

    // Real `code-buddy health` CLI must also succeed while the dispatcher remains wedged.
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

    // Push the recorded heartbeat back beyond threshold -> `code-buddy health` reports `ui_stalled` and nonzero exit.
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

    // Saturate all 16 general client slots with blocked `tools/call` clients.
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

    // Even with all 16 general slots blocked, health probe still gets the live `ui_stalled` snapshot.
    let report = probe_control_socket_health(&socket_path);
    assert_eq!(report.status, HealthStatus::UiStalled);
    assert_eq!(report.pid, Some(std::process::id()));
    assert!(
        report
            .heartbeat_age_ms
            .is_some_and(|age| age > DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS)
    );

    // Meanwhile, a 17th `tools/call` on the overflow pool is rejected as busy (never runs dispatcher).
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

    // 1. Missing socket -> `not_running`, exit 1.
    let missing_sock = dir.path().join("missing.sock");
    let missing_str = missing_sock.to_string_lossy().into_owned();
    let (missing_code, missing_json) =
        run_health_cli_command(&["health", "--socket", &missing_str], false)?;
    assert_eq!(missing_code, Some(1));
    assert_eq!(
        missing_json.get("status").and_then(JsonValue::as_str),
        Some("not_running")
    );

    // 2. Stale dead socket on disk -> `not_running`, exit 1.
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

    // 3. Unset HOME with no `--socket` -> `disabled`, exit 1.
    let (unconfigured_code, unconfigured_json) = run_health_cli_command(&["health"], true)?;
    assert_eq!(unconfigured_code, Some(1));
    assert_eq!(
        unconfigured_json.get("status").and_then(JsonValue::as_str),
        Some("disabled")
    );

    // 4. Listener without `"health"` handler (returns -32601) -> `disabled`, exit 1.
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

    // 5. Silent listener that accepts and never replies -> times out quickly as `ui_stalled` (never hangs).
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

    // 6. Unsafe symlink socket -> `error`, exit 1.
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
