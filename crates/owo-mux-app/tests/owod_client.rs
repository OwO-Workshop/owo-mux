//! Tier 1 & Tier 2 integration tests for the background `owod.sock` `owo-ctl/v1` client
//! and `service/describe` standalone parity (`OwO-Workshop/owo-mux#542`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    AbilityManifest, BackoffConfig, CommandInvokeParams, ConfigChangedParams, ConfigFile,
    CtlServerSession, CtlUnixListener, Envelope, ErrorCode, HealthReportParams, HelloSnapshot,
    HubDrainingParams, HubDrainingReason, HubHandoffMode, MAX_FRAME_BYTES, RegisterParams,
    RegisterResult, ServerConfig, ThemePreset as CtlThemePreset, ThemeSetParams, UpdateDrainParams,
    UpdateDrainResult, UpdatePrepareParams, UpdatePrepareResult, read_frame, write_frame,
};
use owo_mux_app::control_socket::UnixControlListener;
use owo_mux_app::owod_client::{
    EchoSuppressor, OwodClientConfig, OwodClientHandle, OwodClientState, contains_secret_in_json,
    is_data_plane_forbidden_action, mux_ability_manifest, should_auto_connect_owod,
};
use owo_mux_core::{
    ActivePtyPidSnapshot, ApprovalDecision, ControlCommand, JsonValue, McpApprovalQueue, McpPolicy,
    McpPolicyTier, ThemePreset, UiHeartbeat, build_ability_manifest_json, current_epoch_ms,
};
use serde_json::{Map, Value, json};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn temp_test_dir(label: &str) -> TestResult<PathBuf> {
    let unique = format!(
        "owo-mux-owod-test-{label}-{}-{}",
        std::process::id(),
        current_epoch_ms()
    );
    let dir = PathBuf::from("/Volumes/Tabletop/.tmp").join(unique);
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
    Ok(dir)
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn accept_and_register(
    listener: &CtlUnixListener,
) -> TestResult<(UnixStream, RegisterParams, HealthReportParams)> {
    let (stream, peer) = listener.accept_verified()?;
    let mut session = CtlServerSession::new(stream, peer);
    let server_cfg = ServerConfig::default();
    let snapshot = HelloSnapshot {
        theme_preset: CtlThemePreset::OwoBrass,
        config_rev: 1,
    };
    let _hello = session.accept_hello(&server_cfg, "ses_0123456789abcdef".into(), snapshot)?;
    let mut stream = session.into_inner();

    let reg_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let (reg_id, reg_params) = match reg_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "register");
            let parsed: RegisterParams = serde_json::from_value(Value::Object(params))?;
            (id, parsed)
        }
        other => return Err(format!("expected register Req, got {other:?}").into()),
    };
    let reg_res = RegisterResult {
        registered: true,
        service_id: reg_params.service_id.clone(),
        registry_rev: 1,
    };
    let Value::Object(res_map) = serde_json::to_value(&reg_res)? else {
        return Err("RegisterResult did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: reg_id,
            result: res_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let health_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let health_params = match health_env {
        Envelope::Notify { method, params, .. } => {
            assert_eq!(method, "health.report");
            serde_json::from_value::<HealthReportParams>(Value::Object(params))?
        }
        other => return Err(format!("expected health.report Notify, got {other:?}").into()),
    };

    Ok((stream, reg_params, health_params))
}

fn send_req_and_await_res(
    stream: &mut UnixStream,
    id: u64,
    method: &str,
    params: Map<String, Value>,
) -> TestResult<Envelope> {
    write_frame(
        stream,
        &Envelope::Req {
            id,
            method: method.to_owned(),
            params,
        },
        MAX_FRAME_BYTES,
    )?;

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if Instant::now() >= deadline {
            return Err(format!("timed out awaiting response for {method}").into());
        }
        let env = read_frame(stream, MAX_FRAME_BYTES)?;
        match env {
            Envelope::ResOk { id: res_id, .. } | Envelope::ResErr { id: res_id, .. }
                if res_id == id =>
            {
                return Ok(env);
            }
            Envelope::Notify { .. } => continue,
            other => {
                return Err(
                    format!("unexpected envelope while awaiting {method}: {other:?}").into(),
                );
            }
        }
    }
}

fn make_test_config(
    sock_path: PathBuf,
    policy: McpPolicy,
    approvals_dir: PathBuf,
    recorded_commands: Arc<Mutex<Vec<ControlCommand>>>,
    pty_root_pids: HashSet<u32>,
) -> OwodClientConfig {
    let heartbeat = Arc::new(UiHeartbeat::new_now());
    let approvals = Arc::new(Mutex::new(McpApprovalQueue::new()));
    let pty_sessions = Arc::new(move || {
        Some(ActivePtyPidSnapshot {
            root_pids: pty_root_pids.clone(),
            session_by_root_pid: HashMap::new(),
            helper_session_ids: HashSet::new(),
        })
    });
    let dispatcher = Arc::new(move |cmd: ControlCommand| {
        if let Ok(mut list) = recorded_commands.lock() {
            list.push(cmd.clone());
        }
        let mut out = BTreeMap::new();
        out.insert("ok".into(), JsonValue::Bool(true));
        out.insert("tool".into(), JsonValue::String(cmd.tool_name().into()));
        Ok(JsonValue::Object(out))
    });
    let mut cfg = OwodClientConfig::with_defaults(
        Arc::new(move || policy),
        heartbeat,
        pty_sessions,
        approvals,
        None,
        dispatcher,
    );
    cfg.socket_path = Some(sock_path);
    cfg.approvals_dir = Some(approvals_dir);
    cfg.heartbeat_interval = Duration::from_millis(250);
    cfg.backoff_config = BackoffConfig {
        initial_ms: 40,
        max_ms: 120,
        jitter_pct: 10,
    };
    cfg.drain_reconnect_ms = (40, 80);
    cfg.parent_pid_lookup = Arc::new(|_pid| Some(1));
    cfg
}

fn wait_for_state(
    handle: &OwodClientHandle,
    expected: &OwodClientState,
    timeout: Duration,
) -> TestResult {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if &handle.state() == expected {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Err(format!(
        "timed out waiting for state {expected:?}, got {:?}",
        handle.state()
    )
    .into())
}

#[test]
fn hello_register_and_service_describe_parity() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("register")?);
    let owod_sock = tmp.0.join("owod.sock");
    let control_sock = tmp.0.join("control.sock");
    let approvals_dir = tmp.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;

    let listener = CtlUnixListener::bind(&owod_sock)?;
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let cfg = make_test_config(
        owod_sock,
        McpPolicy::default(),
        approvals_dir,
        Arc::clone(&recorded),
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;

    let (_stream, reg, initial_health) = accept_and_register(&listener)?;
    assert_eq!(reg.service_id, "mux");
    assert_eq!(
        reg.direct_socket_path.as_deref(),
        Some("~/Library/Application Support/owo/mux/control.sock")
    );
    assert!(
        reg.abilities
            .commands
            .iter()
            .any(|c| c.name == "mux.health")
    );
    assert!(
        reg.abilities
            .commands
            .iter()
            .any(|c| c.name == "mux.version")
    );
    assert!(
        reg.abilities
            .commands
            .iter()
            .any(|c| c.name == "mux.open_ui_surface")
    );
    assert!(
        reg.abilities
            .events
            .iter()
            .any(|e| e.topic == "mux.session.attention")
    );
    assert!(
        reg.abilities
            .surfaces
            .iter()
            .any(|s| s.surface == owo_ctl::SurfaceKind::Mux)
    );
    assert_eq!(initial_health.service_id, "mux");
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    let _ctl_listener =
        UnixControlListener::bind(control_sock.clone(), McpPolicy::default(), |_cmd| {
            Ok(JsonValue::Object(BTreeMap::new()))
        })?;

    let mut direct = UnixStream::connect(&control_sock)?;
    writeln!(
        direct,
        r#"{{"jsonrpc":"2.0","id":7,"method":"service/describe","params":{{}}}}"#
    )?;
    let mut line = String::new();
    let mut reader = BufReader::new(direct);
    reader.read_line(&mut line)?;
    let resp: Value = serde_json::from_str(&line)?;
    let direct_abilities: AbilityManifest =
        serde_json::from_value(resp["result"]["abilities"].clone())?;
    assert_eq!(direct_abilities, reg.abilities);
    assert_eq!(mux_ability_manifest()?, reg.abilities);
    assert!(!build_ability_manifest_json().to_json_string().is_empty());

    drop(handle);
    Ok(())
}

#[test]
fn command_invoke_policy_approvals_secrets_and_data_plane() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("cmd-invoke")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;
    fs::set_permissions(&approvals_dir, Permissions::from_mode(0o700))?;

    let listener = CtlUnixListener::bind(&owod_sock)?;
    let policy = McpPolicy {
        tier: McpPolicyTier::PromptUser,
        allow_orchestrate: false,
        deny_pty_descendants: true,
        verify_peer_token: true,
        prompt_user_staging: true,
    };
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let cfg = make_test_config(
        owod_sock,
        policy,
        approvals_dir.clone(),
        Arc::clone(&recorded),
        HashSet::new(),
    );
    let approvals_handle = Arc::clone(&cfg.approvals);
    let handle = OwodClientHandle::spawn(cfg)?;

    let (mut stream, _reg, _health) = accept_and_register(&listener)?;

    let health_res = send_req_and_await_res(
        &mut stream,
        2,
        "command.invoke",
        invoke_params("mux.health", Map::new(), None)?,
    )?;
    assert!(matches!(health_res, Envelope::ResOk { .. }));

    let version_res = send_req_and_await_res(
        &mut stream,
        4,
        "command.invoke",
        invoke_params("mux.version", Map::new(), None)?,
    )?;
    assert!(matches!(version_res, Envelope::ResOk { .. }));

    let state_res = send_req_and_await_res(
        &mut stream,
        6,
        "command.invoke",
        invoke_params("mux.get_state", Map::new(), None)?,
    )?;
    assert!(matches!(state_res, Envelope::ResOk { .. }));

    let mut theme_args = Map::new();
    theme_args.insert("preset".into(), Value::String("nord".into()));
    let write_res = send_req_and_await_res(
        &mut stream,
        8,
        "command.invoke",
        invoke_params("mux.set_theme", theme_args.clone(), None)?,
    )?;
    let approval_id = match write_res {
        Envelope::ResErr { error, .. } => {
            assert_eq!(error.code, ErrorCode::ApprovalRequired);
            error
                .approval_id
                .ok_or("expected approval_id on APPROVAL_REQUIRED")?
        }
        other => return Err(format!("expected APPROVAL_REQUIRED, got {other:?}").into()),
    };

    {
        let mut queue = approvals_handle
            .lock()
            .map_err(|err| format!("lock approvals: {err}"))?;
        let _ = queue.resolve_at(&approval_id, ApprovalDecision::Approve, current_epoch_ms())?;
    }

    let mut wrong_theme_args = Map::new();
    wrong_theme_args.insert("preset".into(), Value::String("gruvbox".into()));
    let mismatch_res = send_req_and_await_res(
        &mut stream,
        9,
        "command.invoke",
        invoke_params("mux.set_theme", wrong_theme_args, Some(&approval_id))?,
    )?;
    match mismatch_res {
        Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::Unauthorized),
        other => {
            return Err(
                format!("expected Unauthorized on argument mismatch, got {other:?}").into(),
            );
        }
    }

    let mut get_apr_args = Map::new();
    get_apr_args.insert("approval_id".into(), Value::String(approval_id.clone()));
    let get_apr_res = send_req_and_await_res(
        &mut stream,
        11,
        "command.invoke",
        invoke_params("mux.get_approval", get_apr_args, None)?,
    )?;
    assert!(matches!(get_apr_res, Envelope::ResOk { .. }));

    let approved_res = send_req_and_await_res(
        &mut stream,
        10,
        "command.invoke",
        invoke_params("mux.set_theme", theme_args.clone(), Some(&approval_id))?,
    )?;
    assert!(matches!(approved_res, Envelope::ResOk { .. }));

    let replay_res = send_req_and_await_res(
        &mut stream,
        12,
        "command.invoke",
        invoke_params("mux.set_theme", theme_args, Some(&approval_id))?,
    )?;
    match replay_res {
        Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::Unauthorized),
        other => {
            return Err(format!("expected Unauthorized on token replay, got {other:?}").into());
        }
    }

    let disk_token = "apr_0123456789abcdef";
    let disk_path = approvals_dir.join(format!("{disk_token}.json"));
    let disk_doc = json!({
        "id": disk_token,
        "status": "approved",
        "command": "mux.create_session",
        "expires_at_epoch_ms": current_epoch_ms().saturating_add(600_000),
    });
    fs::write(&disk_path, disk_doc.to_string())?;
    fs::set_permissions(&disk_path, Permissions::from_mode(0o600))?;

    let priv_res = send_req_and_await_res(
        &mut stream,
        14,
        "command.invoke",
        invoke_params("mux.create_session", Map::new(), Some(disk_token))?,
    )?;
    assert!(
        matches!(priv_res, Envelope::ResOk { .. }),
        "expected ResOk for on-disk approved create_session, got {priv_res:?}"
    );
    assert!(!disk_path.exists());

    let mut secret_args = Map::new();
    secret_args.insert(
        "title".into(),
        Value::String("sk-proj-supersecret123456".into()),
    );
    let secret_res = send_req_and_await_res(
        &mut stream,
        16,
        "command.invoke",
        invoke_params("mux.create_session", secret_args, None)?,
    )?;
    match secret_res {
        Envelope::ResErr { error, .. } => {
            assert_eq!(error.code, ErrorCode::SecretRejected);
            assert!(!error.message.contains("supersecret"));
        }
        other => return Err(format!("expected SecretRejected, got {other:?}").into()),
    }

    let dp_res = send_req_and_await_res(
        &mut stream,
        18,
        "command.invoke",
        invoke_params("mux.read_terminal", Map::new(), None)?,
    )?;
    match dp_res {
        Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::PolicyDenied),
        other => {
            return Err(format!("expected PolicyDenied for read_terminal, got {other:?}").into());
        }
    }

    drop(handle);
    Ok(())
}

#[test]
fn command_invoke_enforces_pty_ancestry_denied() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("pty-ancestry")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;

    let listener = CtlUnixListener::bind(&owod_sock)?;
    let mut pty_roots = HashSet::new();
    pty_roots.insert(std::process::id());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let cfg = make_test_config(
        owod_sock,
        McpPolicy::with_orchestrate(true),
        approvals_dir,
        Arc::clone(&recorded),
        pty_roots,
    );
    let handle = OwodClientHandle::spawn(cfg)?;

    let (mut stream, _reg, _health) = accept_and_register(&listener)?;
    let res = send_req_and_await_res(
        &mut stream,
        2,
        "command.invoke",
        invoke_params("mux.create_session", Map::new(), None)?,
    )?;
    match res {
        Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::PtyAncestryDenied),
        other => return Err(format!("expected PtyAncestryDenied, got {other:?}").into()),
    }
    drop(handle);
    Ok(())
}

#[test]
fn theme_config_echo_health_update_drain_and_hub_draining() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("lifecycle")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;

    let listener = CtlUnixListener::bind(&owod_sock)?;
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let config_reloads = Arc::new(AtomicUsize::new(0));
    let drained_flag = Arc::new(AtomicBool::new(false));
    let drained_deadline = Arc::new(AtomicUsize::new(0));

    let mut cfg = make_test_config(
        owod_sock,
        McpPolicy::default(),
        approvals_dir,
        Arc::clone(&recorded),
        HashSet::new(),
    );
    let reloads_clone = Arc::clone(&config_reloads);
    cfg.on_config_changed = Some(Arc::new(move |_params| {
        reloads_clone.fetch_add(1, Ordering::SeqCst);
    }));
    let drained_flag_clone = Arc::clone(&drained_flag);
    let drained_deadline_clone = Arc::clone(&drained_deadline);
    cfg.on_drain = Arc::new(move |deadline_ms| {
        drained_flag_clone.store(true, Ordering::SeqCst);
        drained_deadline_clone.store(usize::try_from(deadline_ms).unwrap_or(0), Ordering::SeqCst);
        true
    });

    let echo_sup = Arc::clone(&cfg.echo_suppressor);
    let handle = OwodClientHandle::spawn(cfg)?;

    let (mut stream, _reg, _health) = accept_and_register(&listener)?;

    let hash_a = "a".repeat(64);
    let theme_params = ThemeSetParams {
        preset: CtlThemePreset::Gruvbox,
        follow_system: None,
        accent_hex: None,
        generation: Some(1),
        blake3: Some(hash_a),
    };
    let Value::Object(theme_map) = serde_json::to_value(&theme_params)? else {
        return Err("ThemeSetParams not object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "theme.set".into(),
            seq: Some(1),
            ts_ms: Some(current_epoch_ms()),
            params: theme_map.clone(),
        },
        MAX_FRAME_BYTES,
    )?;
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "theme.set".into(),
            seq: Some(2),
            ts_ms: Some(current_epoch_ms()),
            params: theme_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let hash_local = "b".repeat(64);
    let hash_new = "c".repeat(64);
    if let Ok(mut sup) = echo_sup.lock() {
        sup.record_local_hash(ConfigFile::MuxToml, hash_local.clone());
    }
    for (seq, hash) in [(3u64, hash_local), (4u64, hash_new)] {
        let cfg_params = ConfigChangedParams {
            file: ConfigFile::MuxToml,
            generation: seq,
            blake3: hash,
            changed_keys: vec!["theme".into()],
        };
        let Value::Object(cfg_map) = serde_json::to_value(&cfg_params)? else {
            return Err("ConfigChangedParams not object".into());
        };
        write_frame(
            &mut stream,
            &Envelope::Notify {
                method: "config.changed".into(),
                seq: Some(seq),
                ts_ms: Some(current_epoch_ms()),
                params: cfg_map,
            },
            MAX_FRAME_BYTES,
        )?;
    }

    let prep_params = UpdatePrepareParams {
        target_version: "0.2.0".into(),
        force: None,
    };
    let Value::Object(prep_map) = serde_json::to_value(&prep_params)? else {
        return Err("UpdatePrepareParams not object".into());
    };
    let prep_res = send_req_and_await_res(&mut stream, 2, "update.prepare", prep_map)?;
    match prep_res {
        Envelope::ResOk { result, .. } => {
            let parsed: UpdatePrepareResult = serde_json::from_value(Value::Object(result))?;
            assert!(parsed.ready);
        }
        other => return Err(format!("expected update.prepare ResOk, got {other:?}").into()),
    }

    let theme_count = recorded
        .lock()
        .map_err(|err| format!("lock recorded: {err}"))?
        .iter()
        .filter(|cmd| {
            matches!(
                cmd,
                ControlCommand::SetTheme {
                    preset: Some(ThemePreset::Gruvbox),
                    ..
                }
            )
        })
        .count();
    assert_eq!(theme_count, 1);
    assert_eq!(config_reloads.load(Ordering::SeqCst), 1);

    let draining_params = HubDrainingParams {
        target_version: "0.2.0".into(),
        reason: HubDrainingReason::SelfUpdate,
        deadline_ms: 2_000,
        reconnect_after_ms: 60,
        handoff_mode: HubHandoffMode::LaunchdFd,
    };
    let Value::Object(draining_map) = serde_json::to_value(&draining_params)? else {
        return Err("HubDrainingParams not object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "hub.draining".into(),
            seq: Some(5),
            ts_ms: Some(current_epoch_ms()),
            params: draining_map,
        },
        MAX_FRAME_BYTES,
    )?;
    drop(stream);

    let (mut stream2, reg2, _health2) = accept_and_register(&listener)?;
    assert_eq!(reg2.service_id, "mux");

    let drain_params = UpdateDrainParams {
        target_version: "0.2.0".into(),
        deadline_ms: Some(4_500),
        timeout_ms: None,
        force: None,
    };
    let Value::Object(drain_map) = serde_json::to_value(&drain_params)? else {
        return Err("UpdateDrainParams not object".into());
    };
    let drain_res = send_req_and_await_res(&mut stream2, 4, "update.drain", drain_map)?;
    match drain_res {
        Envelope::ResOk { result, .. } => {
            let parsed: UpdateDrainResult = serde_json::from_value(Value::Object(result))?;
            assert!(parsed.ready);
            assert_eq!(parsed.flushed, Some(true));
            assert_eq!(parsed.exiting, Some(true));
        }
        other => return Err(format!("expected update.drain ResOk, got {other:?}").into()),
    }
    assert!(drained_flag.load(Ordering::SeqCst));
    assert_eq!(drained_deadline.load(Ordering::SeqCst), 4_500);

    drop(handle);
    Ok(())
}

#[test]
fn security_halted_on_symlink_owod_sock_and_standalone_when_absent() -> TestResult {
    let tmp_absent = TempDirGuard(temp_test_dir("absent")?);
    let absent_sock = tmp_absent.0.join("owod.sock");
    let approvals_dir = tmp_absent.0.join("approvals");
    let cfg = make_test_config(
        absent_sock,
        McpPolicy::default(),
        approvals_dir.clone(),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;
    thread::sleep(Duration::from_millis(80));
    assert_eq!(handle.state(), OwodClientState::Standalone);
    drop(handle);

    let tmp_sym = TempDirGuard(temp_test_dir("symlink")?);
    let target = tmp_sym.0.join("real.sock");
    fs::write(&target, b"")?;
    let symlink_sock = tmp_sym.0.join("owod.sock");
    std::os::unix::fs::symlink(&target, &symlink_sock)?;

    let cfg_sym = make_test_config(
        symlink_sock,
        McpPolicy::default(),
        approvals_dir,
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let handle_sym = OwodClientHandle::spawn(cfg_sym)?;

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if matches!(handle_sym.state(), OwodClientState::SecurityHalted(_)) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "expected SecurityHalted on symlink owod.sock, got {:?}",
                handle_sym.state()
            )
            .into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    drop(handle_sym);

    assert!(contains_secret_in_json(
        &json!({"token": "ghp_1234567890abcdef"})
    ));
    assert!(contains_secret_in_json(&json!({"api_key": "value"})));
    assert!(!contains_secret_in_json(
        &json!({"title": "normal session"})
    ));
    assert!(is_data_plane_forbidden_action("read_terminal"));
    assert!(!is_data_plane_forbidden_action("get_state"));

    let mut sup = EchoSuppressor::new();
    assert!(sup.should_apply(ConfigFile::OwoToml, "abc"));
    assert!(!sup.should_apply(ConfigFile::OwoToml, "abc"));
    assert!(sup.should_apply(ConfigFile::OwoToml, "def"));
    assert!(!should_auto_connect_owod(std::path::Path::new(
        "/tmp/om-m-123/Library/Application Support/owo/mux/control.sock"
    )));
    Ok(())
}

fn invoke_params(
    command: &str,
    arguments: Map<String, Value>,
    approval_token: Option<&str>,
) -> TestResult<Map<String, Value>> {
    let params = CommandInvokeParams {
        command: command.to_owned(),
        arguments,
        timeout_ms: Some(5_000),
        approval_token: approval_token.map(str::to_owned),
    };
    match serde_json::to_value(&params)? {
        Value::Object(map) => Ok(map),
        other => Err(format!("failed to serialize CommandInvokeParams: {other:?}").into()),
    }
}
