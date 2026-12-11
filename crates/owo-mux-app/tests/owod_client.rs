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
    AbilityManifest, BackoffConfig, CommandInvokeParams, ComponentActionResult, ComponentInfo,
    ComponentListParams, ComponentListResult, ComponentStartParams, ComponentState,
    ConfigChangedParams, CtlError, CtlServerSession, CtlUnixListener, Envelope, ErrorCode,
    ErrorObject, EventEmitParams, EventSubscribeParams, EventSubscribeResult, HealthReportParams,
    HelloSnapshot, HubDrainingParams, HubDrainingReason, HubHandoffMode, MAX_EVENT_PAYLOAD_BYTES,
    MAX_FRAME_BYTES, RegisterParams, RegisterResult, ServerConfig, StateDeltaParams, StateEntry,
    StatePublishParams, StateWatchParams, StateWatchResult, SummaryState,
    ThemePreset as CtlThemePreset, ThemeSetParams, UpdateDrainParams, UpdateDrainResult,
    UpdatePrepareParams, UpdatePrepareResult, read_frame, write_frame,
};
use owo_mux_app::control_socket::UnixControlListener;
use owo_mux_app::owod_client::{
    EchoSuppressor, MuxSessionAttentionEvent, OwodClientConfig, OwodClientHandle, OwodClientState,
    SPEAK_EVENT_SUBSCRIPTION_TOPIC, build_mux_session_attention_event,
    build_mux_state_publish_params, contains_secret_in_json, is_data_plane_forbidden_action,
    is_launchd_socket_activation_peer, is_security_halt_error, mux_ability_manifest,
    select_auto_start_components, should_auto_connect_owod,
};
use owo_mux_core::{
    ActivePtyPidSnapshot, ActiveWorkspaceMetadata, ApprovalDecision, ControlCommand, JsonValue,
    MUX_STATE_TABLE_KEY, McpApprovalQueue, McpPolicy, McpPolicyTier, MuxLiveStateSnapshot,
    OwOAvatarState, OwOUiSurface, OwOUiWebViewTarget, SpeakBridgePort, SpeakLiveEventState,
    SpeakRefreshDecision, ThemePreset, UiHeartbeat, UnixSpeakBridgeClient,
    build_ability_manifest_json, current_epoch_ms, evaluate_speak_refresh_tick_with_owod,
};
use serde_json::{Map, Value, json};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn temp_test_dir(label: &str) -> TestResult<PathBuf> {
    static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(1);
    let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let short_label: String = label.chars().take(8).collect();
    let unique = format!("om-{short_label}-{}-{seq}", std::process::id());
    let base = std::env::var_os("OWO_MUX_TEST_TMP_ROOT")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(unique);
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
    accept_and_register_with_state_snapshot(listener, Vec::new())
}

fn accept_and_register_with_state_snapshot(
    listener: &CtlUnixListener,
    initial_snapshot: Vec<StateEntry>,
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

    let sub_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let (sub_id, sub_params) = match sub_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "event.subscribe");
            let parsed: EventSubscribeParams = serde_json::from_value(Value::Object(params))?;
            assert_eq!(parsed.topics, vec![SPEAK_EVENT_SUBSCRIPTION_TOPIC]);
            (id, parsed)
        }
        other => return Err(format!("expected event.subscribe Req, got {other:?}").into()),
    };
    let sub_res = EventSubscribeResult {
        subscribed: sub_params.topics,
    };
    let Value::Object(sub_map) = serde_json::to_value(&sub_res)? else {
        return Err("EventSubscribeResult did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: sub_id,
            result: sub_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let watch_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let watch_id = match watch_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "state.watch");
            let parsed: StateWatchParams = serde_json::from_value(Value::Object(params))?;
            parsed.validate()?;
            id
        }
        other => return Err(format!("expected state.watch Req, got {other:?}").into()),
    };
    let watch_res = StateWatchResult {
        subscribed: true,
        snapshot: initial_snapshot,
    };
    let Value::Object(watch_map) = serde_json::to_value(&watch_res)? else {
        return Err("StateWatchResult did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: watch_id,
            result: watch_map,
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
    cfg.auto_start_installed_components = false;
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
    assert!(reg.abilities.surfaces.iter().any(|s| s.surface == "mux"));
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
        Value::String(concat!("sk-", "proj-supersecret123456").into()),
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

    let read_approval_res = send_req_and_await_res(
        &mut stream,
        18,
        "command.invoke",
        invoke_params("mux.read_terminal", Map::new(), None)?,
    )?;
    match read_approval_res {
        Envelope::ResErr { error, .. } => {
            assert_eq!(error.code, ErrorCode::ApprovalRequired);
        }
        other => {
            return Err(
                format!("expected ApprovalRequired for mux.read_terminal under PromptUser, got {other:?}")
                    .into(),
            );
        }
    }

    let read_token = "apr_fedcba9876543210";
    let read_approval_path = approvals_dir.join(format!("{read_token}.json"));
    let read_approval_doc = json!({
        "id": read_token,
        "status": "approved",
        "command": "mux.read_terminal",
        "expires_at_epoch_ms": current_epoch_ms().saturating_add(600_000),
    });
    fs::write(&read_approval_path, read_approval_doc.to_string())?;
    fs::set_permissions(&read_approval_path, Permissions::from_mode(0o600))?;
    let read_res = send_req_and_await_res(
        &mut stream,
        19,
        "command.invoke",
        invoke_params("mux.read_terminal", Map::new(), Some(read_token))?,
    )?;
    match read_res {
        Envelope::ResOk { result, .. } => {
            assert_eq!(
                result.get("command").and_then(Value::as_str),
                Some("mux.read_terminal")
            );
        }
        other => {
            return Err(format!("expected ResOk for approved mux.read_terminal, got {other:?}").into());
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
        McpPolicy {
            deny_pty_descendants: true,
            ..McpPolicy::with_orchestrate(true)
        },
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
        sup.record_local_hash("mux.toml", hash_local.clone());
    }
    for (seq, hash) in [(3u64, hash_local), (4u64, hash_new)] {
        let cfg_params = ConfigChangedParams {
            file: "mux.toml".into(),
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
    assert!(!is_data_plane_forbidden_action("read_terminal"));
    assert!(!is_data_plane_forbidden_action("get_state"));

    let mut sup = EchoSuppressor::new();
    assert!(sup.should_apply("owo.toml", "abc"));
    assert!(!sup.should_apply("owo.toml", "abc"));
    assert!(sup.should_apply("owo.toml", "def"));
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

#[test]
fn command_invoke_open_ui_surface_routes_surface_and_path_over_owod_sock() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("open-ui-surface")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    let listener = CtlUnixListener::bind(&owod_sock)?;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let policy = McpPolicy {
        tier: McpPolicyTier::Allow,
        ..McpPolicy::default()
    };
    let cfg = make_test_config(
        owod_sock,
        policy,
        approvals_dir,
        Arc::clone(&recorded),
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut server_stream, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    // 1. Open surface with optional deep-link route path.
    let mut args1 = Map::new();
    args1.insert("surface".into(), json!("speak"));
    args1.insert("path".into(), json!("settings"));
    let res = send_req_and_await_res(
        &mut server_stream,
        2,
        "command.invoke",
        invoke_params("mux.open_ui_surface", args1, None)?,
    )?;
    assert!(matches!(res, Envelope::ResOk { id: 2, .. }));

    // 2. Open surface without path.
    let mut args2 = Map::new();
    args2.insert("surface".into(), json!("config"));
    let res2 = send_req_and_await_res(
        &mut server_stream,
        4,
        "command.invoke",
        invoke_params("mux.open_ui_surface", args2, None)?,
    )?;
    assert!(matches!(res2, Envelope::ResOk { id: 4, .. }));

    let cmds = recorded
        .lock()
        .map_err(|_| "recorded lock poisoned")?
        .clone();
    assert!(cmds.contains(&ControlCommand::OpenUiSurface {
        target: OwOUiWebViewTarget::new(OwOUiSurface::Speak, Some("settings"))?,
    }));
    assert!(cmds.contains(&ControlCommand::OpenUiSurface {
        target: OwOUiWebViewTarget::new(OwOUiSurface::Config, None)?,
    }));

    drop(handle);
    Ok(())
}

#[test]
fn speak_event_subscription_drives_live_updates_and_falls_back_on_disconnect() -> TestResult {
    let tmp = TempDirGuard(temp_test_dir("speak-events")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    let listener = CtlUnixListener::bind(&owod_sock)?;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let live_state = Arc::new(Mutex::new(SpeakLiveEventState::default()));
    let live_state_cb = Arc::clone(&live_state);

    let mut cfg = make_test_config(
        owod_sock,
        McpPolicy::default(),
        approvals_dir,
        recorded,
        HashSet::new(),
    );
    cfg.on_speak_event = Some(Arc::new(move |update| {
        if let Ok(mut guard) = live_state_cb.lock() {
            guard.apply_event(update.clone());
        }
    }));

    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut server_stream, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    assert!(handle.is_speak_events_subscribed());

    // While owod is connected and subscribed, timer polling is suppressed.
    assert_eq!(
        evaluate_speak_refresh_tick_with_owod(
            handle.is_speak_events_subscribed(),
            false,
            true,
            true,
            false,
            Some(0),
            Some(0),
            60_000,
        ),
        SpeakRefreshDecision::None
    );

    // Push speak.dictation.committed event.emit from owod.
    let mut payload = Map::new();
    payload.insert("dictating".into(), Value::Bool(false));
    payload.insert("record_id".into(), Value::String("rec_live_001".into()));
    let emit = EventEmitParams {
        topic: "speak.dictation.committed".into(),
        source_service: "speak".into(),
        payload,
    };
    let Value::Object(emit_map) = serde_json::to_value(&emit)? else {
        return Err("EventEmitParams did not serialize to object".into());
    };
    write_frame(
        &mut server_stream,
        &Envelope::Notify {
            method: "event.emit".into(),
            seq: Some(1),
            ts_ms: Some(current_epoch_ms()),
            params: emit_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(guard) = live_state.lock()
            && guard.events_received >= 1
        {
            assert_eq!(guard.last_record_id.as_deref(), Some("rec_live_001"));
            assert!(guard.pending_refresh);
            assert_eq!(
                evaluate_speak_refresh_tick_with_owod(
                    handle.is_speak_events_subscribed(),
                    guard.pending_refresh,
                    true,
                    true,
                    false,
                    Some(60_000),
                    Some(60_000),
                    60_010,
                ),
                SpeakRefreshDecision::FullRefresh
            );
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for speak.* event.emit callback".into());
        }
        thread::sleep(Duration::from_millis(15));
    }

    // Stop owod server: client returns to Standalone, clears subscription, and Pillar 1 polling resumes.
    drop(server_stream);
    drop(listener);
    wait_for_state(
        &handle,
        &OwodClientState::Standalone,
        Duration::from_secs(3),
    )?;
    assert!(!handle.is_speak_events_subscribed());
    assert_eq!(
        evaluate_speak_refresh_tick_with_owod(
            handle.is_speak_events_subscribed(),
            false,
            true,
            true,
            false,
            Some(1_000),
            Some(1_000),
            5_000,
        ),
        SpeakRefreshDecision::FullRefresh
    );

    drop(handle);
    Ok(())
}

#[test]
fn mux_session_attention_event_enforces_4kib_limit_rejects_secrets_and_emits_over_owod_sock()
-> TestResult {
    // 1. Valid metadata-only payload (including host aliases like "desk-mini") is <= 4_096 B and
    // contains zero PTY text or secrets.
    let valid_event = MuxSessionAttentionEvent {
        session_id: 42,
        needs_attention: true,
        host_id: "desk-mini".into(),
        state: "needs_attention".into(),
        agent: Some("claude".into()),
        ts_ms: 1_700_000_000_000,
    };
    let built = build_mux_session_attention_event(&valid_event)?;
    let encoded = serde_json::to_vec(&built.payload)?;
    assert!(encoded.len() <= MAX_EVENT_PAYLOAD_BYTES);
    assert!(!contains_secret_in_json(&Value::Object(built.payload)));

    // 2. Oversized payload (> 4_096 B) fails closed.
    let oversized_event = MuxSessionAttentionEvent {
        session_id: 42,
        needs_attention: true,
        host_id: "h".repeat(MAX_EVENT_PAYLOAD_BYTES + 128),
        state: "needs_attention".into(),
        agent: None,
        ts_ms: 1_700_000_000_000,
    };
    assert!(build_mux_session_attention_event(&oversized_event).is_err());

    // 3. Secret material (RULE-036) in any metadata field fails closed.
    let secret_event = MuxSessionAttentionEvent {
        session_id: 42,
        needs_attention: true,
        host_id: "sk-live-secret-token-value".into(),
        state: "needs_attention".into(),
        agent: None,
        ts_ms: 1_700_000_000_000,
    };
    assert!(build_mux_session_attention_event(&secret_event).is_err());

    // 4. End-to-end emission over live owod.sock.
    let tmp = TempDirGuard(temp_test_dir("attention-emit")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    let listener = CtlUnixListener::bind(&owod_sock)?;
    let cfg = make_test_config(
        owod_sock,
        McpPolicy::default(),
        approvals_dir,
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut server_stream, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    assert!(handle.emit_session_attention(&valid_event)?);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if Instant::now() >= deadline {
            return Err("timed out waiting for mux.session.attention event.emit".into());
        }
        let env = read_frame(&mut server_stream, MAX_FRAME_BYTES)?;
        if let Envelope::Notify { method, params, .. } = env
            && method == "event.emit"
        {
            let parsed: EventEmitParams = serde_json::from_value(Value::Object(params))?;
            assert_eq!(parsed.topic, "mux.session.attention");
            assert_eq!(parsed.source_service, "mux");
            assert_eq!(parsed.payload.get("session_id"), Some(&json!(42)));
            assert_eq!(parsed.payload.get("needs_attention"), Some(&json!(true)));
            assert!(serde_json::to_vec(&parsed.payload)?.len() <= MAX_EVENT_PAYLOAD_BYTES);
            break;
        }
    }

    drop(handle);
    Ok(())
}

#[test]
fn owod_config_changed_and_kqueue_watcher_deduplicate_with_real_blake3() -> TestResult {
    use owo_mux_app::config_watcher::{ConfigDirWatcher, ConfigReloadEvent};
    use owo_mux_core::{
        HostId, RemoteHostConfig, add_remote_host_to_config_path_with_hook, blake3_hex,
    };
    use std::sync::mpsc;

    let tmp = TempDirGuard(temp_test_dir("cfg-dedup")?);
    let owod_sock = tmp.0.join("owod.sock");
    let approvals_dir = tmp.0.join("approvals");
    let cfg_dir = tmp.0.join("cfg");
    fs::create_dir_all(&approvals_dir)?;
    fs::create_dir_all(&cfg_dir)?;

    let listener = CtlUnixListener::bind(&owod_sock)?;
    let (reload_tx, reload_rx) = mpsc::channel::<ConfigReloadEvent>();

    let mut cfg = make_test_config(
        owod_sock,
        McpPolicy::default(),
        approvals_dir,
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let owod_tx = reload_tx.clone();
    cfg.on_config_changed = Some(Arc::new(move |params| {
        let _ = owod_tx.send(ConfigReloadEvent {
            file: params.file.clone(),
            blake3: params.blake3.clone(),
        });
    }));
    let echo_sup = Arc::clone(&cfg.echo_suppressor);
    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut server_stream, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    let kq_tx = reload_tx.clone();
    let _watcher = ConfigDirWatcher::spawn(
        cfg_dir.clone(),
        Arc::clone(&echo_sup),
        Arc::new(move |ev| {
            let _ = kq_tx.send(ev);
        }),
    )?;

    let host = RemoteHostConfig::new(HostId::new("box1"), "Box 1", "box1")?;
    let mux_path = cfg_dir.join("mux.toml");
    let echo_for_hook = Arc::clone(&echo_sup);
    let local_hash = add_remote_host_to_config_path_with_hook(&mux_path, &host, |digest| {
        if let Ok(mut sup) = echo_for_hook.lock() {
            sup.record_local_hash("mux.toml", digest);
        }
    })?;

    let local_cfg_params = ConfigChangedParams {
        file: "mux.toml".into(),
        changed_keys: vec!["hosts.box1".into()],
        generation: 1,
        blake3: local_hash,
    };
    let Value::Object(local_map) = serde_json::to_value(&local_cfg_params)? else {
        return Err("ConfigChangedParams not object".into());
    };
    write_frame(
        &mut server_stream,
        &Envelope::Notify {
            method: "config.changed".into(),
            seq: Some(1),
            ts_ms: Some(current_epoch_ms()),
            params: local_map,
        },
        MAX_FRAME_BYTES,
    )?;
    assert!(reload_rx.recv_timeout(Duration::from_millis(350)).is_err());

    let owo_body = "[theme]\npreset = \"tokyo_night\"\n";
    let owo_hash = blake3_hex(owo_body.as_bytes());
    let owo_params = ConfigChangedParams {
        file: "owo.toml".into(),
        changed_keys: vec!["theme.preset".into()],
        generation: 2,
        blake3: owo_hash.clone(),
    };
    let Value::Object(owo_map) = serde_json::to_value(&owo_params)? else {
        return Err("ConfigChangedParams not object".into());
    };
    write_frame(
        &mut server_stream,
        &Envelope::Notify {
            method: "config.changed".into(),
            seq: Some(2),
            ts_ms: Some(current_epoch_ms()),
            params: owo_map,
        },
        MAX_FRAME_BYTES,
    )?;
    fs::write(cfg_dir.join("owo.toml"), owo_body)?;

    let ev = reload_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|err| format!("expected one reload for owo.toml: {err}"))?;
    assert_eq!(ev.file, "owo.toml");
    assert_eq!(ev.blake3, owo_hash);
    assert!(reload_rx.recv_timeout(Duration::from_millis(350)).is_err());

    drop(handle);
    Ok(())
}

fn read_next_state_publish(
    stream: &mut UnixStream,
    timeout: Duration,
) -> TestResult<StatePublishParams> {
    let deadline = Instant::now() + timeout;
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    loop {
        if Instant::now() >= deadline {
            return Err("timed out waiting for state.publish notify".into());
        }
        match read_frame(stream, MAX_FRAME_BYTES) {
            Ok(Envelope::Notify { method, params, .. }) if method == "state.publish" => {
                let parsed: StatePublishParams = serde_json::from_value(Value::Object(params))?;
                return Ok(parsed);
            }
            Ok(Envelope::Notify { .. }) => continue,
            Ok(other) => {
                return Err(
                    format!("unexpected envelope while awaiting state.publish: {other:?}").into(),
                );
            }
            Err(owo_ctl::CtlError::Io { ref source, .. })
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => return Err(Box::new(err)),
        }
    }
}

#[test]
fn state_publish_fires_on_connect_transitions_reconnect_suppresses_duplicates_and_blocks_secrets()
-> TestResult {
    let dir = TempDirGuard(temp_test_dir("stpub")?);
    let sock_path = dir.0.join("owod.sock");
    let approvals_dir = dir.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;
    let listener = CtlUnixListener::bind(&sock_path)?;

    let initial_snapshot = MuxLiveStateSnapshot {
        summary_state: OwOAvatarState::Idle,
        active_session_count: 0,
        attention_count: 0,
        error_count: 0,
        total_session_count: 1,
        active_workspace: Some(ActiveWorkspaceMetadata {
            session_label: "Shell".into(),
            folder_name: None,
            host_id: "local".into(),
        }),
    };
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        approvals_dir,
        recorded,
        HashSet::new(),
    );
    cfg.drain_reconnect_ms = (20, 40);
    let handle = OwodClientHandle::spawn(cfg)?;
    let _ = handle.publish_state(&initial_snapshot)?;

    let (mut stream1, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    let first_pub = read_next_state_publish(&mut stream1, Duration::from_secs(2))?;
    assert_eq!(first_pub.service_id, "mux");
    assert_eq!(first_pub.key, MUX_STATE_TABLE_KEY);
    assert_eq!(first_pub.summary_state, Some(SummaryState::Idle));
    assert_eq!(
        first_pub.payload.get("active_session_count"),
        Some(&json!(0))
    );

    assert!(!handle.publish_state(&initial_snapshot)?);
    assert!(read_next_state_publish(&mut stream1, Duration::from_millis(250)).is_err());

    let working_snapshot = MuxLiveStateSnapshot {
        summary_state: OwOAvatarState::Working,
        active_session_count: 2,
        attention_count: 0,
        error_count: 0,
        total_session_count: 2,
        active_workspace: Some(ActiveWorkspaceMetadata {
            session_label: "Claude".into(),
            folder_name: Some("Backend".into()),
            host_id: "local".into(),
        }),
    };
    assert!(handle.publish_state(&working_snapshot)?);
    let second_pub = read_next_state_publish(&mut stream1, Duration::from_secs(2))?;
    assert_eq!(second_pub.summary_state, Some(SummaryState::Working));
    assert_eq!(
        second_pub.payload.get("active_session_count"),
        Some(&json!(2))
    );

    let secret_snapshot = MuxLiveStateSnapshot {
        summary_state: OwOAvatarState::Working,
        active_session_count: 1,
        attention_count: 0,
        error_count: 0,
        total_session_count: 1,
        active_workspace: Some(ActiveWorkspaceMetadata {
            session_label: concat!("ghp_", "1234567890abcdef", "1234567890abcdef").into(),
            folder_name: None,
            host_id: "local".into(),
        }),
    };
    assert!(build_mux_state_publish_params(&secret_snapshot).is_err());
    assert!(handle.publish_state(&secret_snapshot).is_err());

    let draining = HubDrainingParams {
        target_version: "0.2.0".into(),
        reason: HubDrainingReason::SelfUpdate,
        deadline_ms: 2_000,
        reconnect_after_ms: 25,
        handoff_mode: HubHandoffMode::LaunchdFd,
    };
    let Value::Object(drain_map) = serde_json::to_value(&draining)? else {
        return Err("HubDrainingParams not object".into());
    };
    write_frame(
        &mut stream1,
        &Envelope::Notify {
            method: "hub.draining".into(),
            seq: Some(1),
            ts_ms: Some(current_epoch_ms()),
            params: drain_map,
        },
        MAX_FRAME_BYTES,
    )?;
    drop(stream1);

    let (mut stream2, _, _) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    let reconnect_pub = read_next_state_publish(&mut stream2, Duration::from_secs(2))?;
    assert_eq!(reconnect_pub.summary_state, Some(SummaryState::Working));
    assert_eq!(
        reconnect_pub.payload.get("active_session_count"),
        Some(&json!(2))
    );

    drop(handle);
    Ok(())
}

#[test]
fn state_watch_updates_ecosystem_cache_for_arbitrary_unknown_services_and_clears_on_disconnect()
-> TestResult {
    let dir = TempDirGuard(temp_test_dir("stwatch")?);
    let sock_path = dir.0.join("owod.sock");
    let approvals_dir = dir.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;
    let listener = CtlUnixListener::bind(&sock_path)?;

    let (badge_tx, badge_rx) = std::sync::mpsc::channel();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        approvals_dir,
        recorded,
        HashSet::new(),
    );
    cfg.on_ecosystem_state = Some(Arc::new(move |cache| {
        let _ = badge_tx.send(cache.project_badges(Some("mux")));
    }));
    let handle = OwodClientHandle::spawn(cfg)?;

    let mut print_payload = Map::new();
    print_payload.insert("display_name".into(), json!("OwO Print"));
    let initial_entries = vec![
        StateEntry {
            service_id: "print".into(),
            key: MUX_STATE_TABLE_KEY.into(),
            summary_state: Some(SummaryState::Working),
            payload: print_payload,
            updated_at_unix_ms: 1_000,
        },
        StateEntry {
            service_id: "custom-plugin".into(),
            key: "status".into(),
            summary_state: Some(SummaryState::Thinking),
            payload: Map::new(),
            updated_at_unix_ms: 1_001,
        },
        StateEntry {
            service_id: "mux".into(),
            key: MUX_STATE_TABLE_KEY.into(),
            summary_state: Some(SummaryState::Idle),
            payload: Map::new(),
            updated_at_unix_ms: 1_002,
        },
    ];
    let (mut stream, _, _) = accept_and_register_with_state_snapshot(&listener, initial_entries)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    assert!(handle.is_state_watch_subscribed());

    let initial_badges = badge_rx.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(initial_badges.len(), 2);
    assert_eq!(initial_badges[0].service_id, "custom-plugin");
    assert_eq!(initial_badges[0].summary_state, OwOAvatarState::Thinking);
    assert_eq!(initial_badges[1].service_id, "print");
    assert_eq!(initial_badges[1].display_label, "OwO Print");
    assert_eq!(initial_badges[1].summary_state, OwOAvatarState::Working);

    let maker_delta = StateDeltaParams {
        service_id: "maker".into(),
        key: MUX_STATE_TABLE_KEY.into(),
        removed: false,
        summary_state: Some(SummaryState::Alert),
        payload: Some(Map::new()),
        updated_at_unix_ms: 2_000,
    };
    let Value::Object(maker_map) = serde_json::to_value(&maker_delta)? else {
        return Err("StateDeltaParams not object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "state.delta".into(),
            seq: Some(1),
            ts_ms: Some(2_000),
            params: maker_map,
        },
        MAX_FRAME_BYTES,
    )?;
    let after_maker = badge_rx.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(after_maker.len(), 3);
    assert!(
        after_maker
            .iter()
            .any(|b| b.service_id == "maker" && b.summary_state == OwOAvatarState::Alert)
    );

    let remove_print = StateDeltaParams {
        service_id: "print".into(),
        key: MUX_STATE_TABLE_KEY.into(),
        removed: true,
        summary_state: None,
        payload: None,
        updated_at_unix_ms: 2_500,
    };
    let Value::Object(remove_map) = serde_json::to_value(&remove_print)? else {
        return Err("StateDeltaParams not object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "state.delta".into(),
            seq: Some(2),
            ts_ms: Some(2_500),
            params: remove_map,
        },
        MAX_FRAME_BYTES,
    )?;
    let after_remove = badge_rx.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(after_remove.len(), 2);
    assert!(!after_remove.iter().any(|b| b.service_id == "print"));

    drop(stream);
    drop(listener);
    let after_disconnect = badge_rx.recv_timeout(Duration::from_secs(3))?;
    assert!(after_disconnect.is_empty());
    assert!(handle.ecosystem_state_snapshot().is_empty());

    drop(handle);
    Ok(())
}

#[test]
fn pillar1_standalone_without_owod_keeps_direct_speak_socket_fallback_intact() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("p1alone")?);
    let missing_owod_sock = dir.0.join("missing-owod.sock");
    let approvals_dir = dir.0.join("approvals");
    fs::create_dir_all(&approvals_dir)?;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let cfg = make_test_config(
        missing_owod_sock.clone(),
        McpPolicy::default(),
        approvals_dir,
        recorded,
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;
    thread::sleep(Duration::from_millis(120));
    assert_eq!(handle.state(), OwodClientState::Standalone);
    assert!(!handle.is_state_watch_subscribed());
    assert!(handle.ecosystem_state_snapshot().is_empty());
    assert!(!missing_owod_sock.exists());

    let snapshot = MuxLiveStateSnapshot {
        summary_state: OwOAvatarState::Idle,
        active_session_count: 0,
        attention_count: 0,
        error_count: 0,
        total_session_count: 0,
        active_workspace: None,
    };
    assert!(!handle.publish_state(&snapshot)?);

    let speak_sock = dir.0.join("speak-control.sock");
    let speak_listener = std::os::unix::net::UnixListener::bind(&speak_sock)?;
    fs::set_permissions(&speak_sock, Permissions::from_mode(0o600))?;
    let server = thread::spawn(move || -> Result<(), String> {
        let (mut conn, _) = speak_listener.accept().map_err(|err| err.to_string())?;
        let mut reader = BufReader::new(conn.try_clone().map_err(|err| err.to_string())?);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|err| err.to_string())?;
        let reply = json!({
            "ok": true,
            "data": {
                "version": "0.1.0",
                "protocol_version": 1,
                "standalone": true,
                "transcript_count": 3,
                "encrypted": true,
                "latest_updated_at_unix_ms": 1_700_000_000_000u64
            }
        });
        writeln!(conn, "{reply}").map_err(|err| err.to_string())?;
        conn.flush().map_err(|err| err.to_string())?;
        Ok(())
    });

    let speak_client = UnixSpeakBridgeClient::new(vec![speak_sock]);
    let status = speak_client.fetch_status()?;
    assert!(status.standalone);
    assert!(status.encrypted);
    assert_eq!(status.transcript_count, 3);
    match server.join() {
        Ok(res) => res.map_err(std::io::Error::other)?,
        Err(_) => return Err("mock speak server thread panicked".into()),
    }

    drop(handle);
    Ok(())
}

#[test]
fn owo_ctl_semver_constants_and_compat_helper_match_upstream() {
    use owo_ctl::{
        MIN_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION_STR, PROTOCOL_VERSION, PROTOCOL_VERSION_STR,
    };
    use owo_mux_app::owod_client::is_compatible_protocol_semver;
    use owo_mux_core::{OWO_CTL_MIN_PROTOCOL_SEMVER, OWO_CTL_PROTOCOL_SEMVER};

    assert_eq!(OWO_CTL_PROTOCOL_SEMVER, PROTOCOL_VERSION_STR);
    assert_eq!(OWO_CTL_MIN_PROTOCOL_SEMVER, MIN_PROTOCOL_VERSION_STR);
    assert_eq!(OWO_CTL_PROTOCOL_SEMVER, PROTOCOL_VERSION.to_string());
    assert_eq!(OWO_CTL_MIN_PROTOCOL_SEMVER, MIN_PROTOCOL_VERSION.to_string());

    for valid in ["2.0.0", "2.0.1", "2.3.1", "2.99.0"] {
        assert!(
            is_compatible_protocol_semver(valid),
            "expected {valid} to be compatible"
        );
    }
    for invalid in [
        "1.0.0",
        "1.9.9",
        "3.0.0",
        "0.0.0",
        "bad",
        "",
        "02.0.0",
        "2.0",
        "2.0.0-alpha",
        "2.0.0+build",
    ] {
        assert!(
            !is_compatible_protocol_semver(invalid),
            "expected {invalid} to be rejected"
        );
    }
}

#[test]
fn owod_client_handshake_register_health_and_version_emit_semver_2_0_0() -> TestResult {
    use owo_ctl::{
        AbilitiesGetResult, CommandInvokeResult, HelloParams, PROTOCOL_VERSION_STR,
        ProtocolTransport,
    };

    let dir = TempDirGuard(temp_test_dir("semver2")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let server_thread =
        thread::spawn(move || -> Result<std::os::unix::net::UnixStream, String> {
        let (stream, peer) = listener.accept_verified().map_err(|e| e.to_string())?;
        let mut session = CtlServerSession::new(stream, peer);
        let server_cfg = ServerConfig::default();
        let snapshot = HelloSnapshot {
            theme_preset: CtlThemePreset::OwoBrass,
            config_rev: 1,
        };
        let hello: HelloParams = session
            .accept_hello(&server_cfg, "ses_0123456789abcdef".into(), snapshot)
            .map_err(|e| e.to_string())?;
        if hello.protocol_version.to_string() != PROTOCOL_VERSION_STR
            || hello.min_protocol_version.to_string() != PROTOCOL_VERSION_STR
        {
            return Err(format!(
                "unexpected hello versions: {} / {}",
                hello.protocol_version, hello.min_protocol_version
            ));
        }
        let mut stream = session.into_inner();

        let reg_env = read_frame(&mut stream, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        let (reg_id, reg_params) = match reg_env {
            Envelope::Req { id, method, params } if method == "register" => {
                let parsed: RegisterParams =
                    serde_json::from_value(Value::Object(params)).map_err(|e| e.to_string())?;
                parsed.abilities.validate().map_err(|e| e.to_string())?;
                (id, parsed)
            }
            other => return Err(format!("expected register Req, got {other:?}")),
        };
        let reg_res = RegisterResult {
            registered: true,
            service_id: reg_params.service_id,
            registry_rev: 1,
        };
        let Value::Object(res_map) = serde_json::to_value(&reg_res).map_err(|e| e.to_string())?
        else {
            return Err("RegisterResult not object".into());
        };
        write_frame(
            &mut stream,
            &Envelope::ResOk {
                id: reg_id,
                result: res_map,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        let sub_env = read_frame(&mut stream, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        let (sub_id, sub_params) = match sub_env {
            Envelope::Req { id, method, params } if method == "event.subscribe" => {
                let parsed: EventSubscribeParams =
                    serde_json::from_value(Value::Object(params)).map_err(|e| e.to_string())?;
                (id, parsed)
            }
            other => return Err(format!("expected event.subscribe, got {other:?}")),
        };
        let Value::Object(sub_map) = serde_json::to_value(EventSubscribeResult {
            subscribed: sub_params.topics,
        })
        .map_err(|e| e.to_string())?
        else {
            return Err("EventSubscribeResult not object".into());
        };
        write_frame(
            &mut stream,
            &Envelope::ResOk {
                id: sub_id,
                result: sub_map,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        let watch_env = read_frame(&mut stream, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        let watch_id = match watch_env {
            Envelope::Req { id, method, .. } if method == "state.watch" => id,
            other => return Err(format!("expected state.watch, got {other:?}")),
        };
        let Value::Object(watch_map) = serde_json::to_value(StateWatchResult {
            subscribed: true,
            snapshot: Vec::new(),
        })
        .map_err(|e| e.to_string())?
        else {
            return Err("StateWatchResult not object".into());
        };
        write_frame(
            &mut stream,
            &Envelope::ResOk {
                id: watch_id,
                result: watch_map,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        let health_env = read_frame(&mut stream, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        match health_env {
            Envelope::Notify { method, params, .. } if method == "health.report" => {
                if params.get("ctl_protocol_version").and_then(Value::as_str)
                    != Some(PROTOCOL_VERSION_STR)
                {
                    return Err(format!(
                        "health.report missing ctl_protocol_version 2.0.0: {params:?}"
                    ));
                }
                let _: HealthReportParams =
                    serde_json::from_value(Value::Object(params)).map_err(|e| e.to_string())?;
            }
            other => return Err(format!("expected health.report, got {other:?}")),
        }

        let ab_res = send_req_and_await_res(&mut stream, 2, "abilities.get", Map::new())
            .map_err(|e| e.to_string())?;
        let Envelope::ResOk { result, .. } = ab_res else {
            return Err(format!("expected abilities.get ResOk, got {ab_res:?}"));
        };
        let abilities_res: AbilitiesGetResult =
            serde_json::from_value(Value::Object(result)).map_err(|e| e.to_string())?;
        let mux_rec = abilities_res
            .products
            .first()
            .ok_or("missing mux record in abilities.get")?;
        if mux_rec.protocol_version.as_deref() != Some(PROTOCOL_VERSION_STR)
            || mux_rec.negotiated_protocol_version.as_deref() != Some(PROTOCOL_VERSION_STR)
            || mux_rec.transport != Some(ProtocolTransport::Owod)
        {
            return Err(format!("unexpected ProductAbilitiesRecord: {mux_rec:?}"));
        }

        for (req_id, cmd, check_protocol_version) in
            [(4, "mux.health", false), (6, "mux.version", true)]
        {
            let invoke = CommandInvokeParams {
                command: cmd.into(),
                arguments: Map::new(),
                approval_token: None,
                timeout_ms: None,
            };
            let Value::Object(inv_map) =
                serde_json::to_value(&invoke).map_err(|e| e.to_string())?
            else {
                return Err("invoke not object".into());
            };
            let res = send_req_and_await_res(&mut stream, req_id, "command.invoke", inv_map)
                .map_err(|e| e.to_string())?;
            let Envelope::ResOk { result, .. } = res else {
                return Err(format!("expected {cmd} ResOk, got {res:?}"));
            };
            let parsed: CommandInvokeResult =
                serde_json::from_value(Value::Object(result)).map_err(|e| e.to_string())?;
            if parsed
                .output
                .get("ctl_protocol_version")
                .and_then(Value::as_str)
                != Some(PROTOCOL_VERSION_STR)
            {
                return Err(format!(
                    "{cmd} missing ctl_protocol_version 2.0.0: {:?}",
                    parsed.output
                ));
            }
            if check_protocol_version
                && parsed.output.get("protocol_version").and_then(Value::as_str)
                    != Some(PROTOCOL_VERSION_STR)
            {
                return Err(format!(
                    "{cmd} missing protocol_version 2.0.0: {:?}",
                    parsed.output
                ));
            }
        }

        Ok(stream)
    });

    let config = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );

    let handle = OwodClientHandle::spawn(config)?;
    let server_res = server_thread.join().map_err(|_| "server panicked")?;
    let _stream = server_res.map_err(std::io::Error::other)?;
    assert_eq!(handle.state(), OwodClientState::Connected);
    drop(handle);
    Ok(())
}

#[test]
fn owod_client_degrades_cleanly_to_standalone_on_incompatible_or_malformed_negotiated_semver()
-> TestResult {
    for (label, raw_reply) in [
        (
            "major1",
            json!({
                "protocol": "owo-ctl",
                "negotiated_protocol_version": "1.0.0",
                "server_protocol_version": "1.0.0",
                "server_min_protocol_version": "1.0.0",
                "daemon_version": "0.1.0",
                "session_id": "ses_0123456789abcdef",
                "max_frame_bytes": MAX_FRAME_BYTES,
                "ping_interval_ms": 15000,
                "idle_timeout_ms": 60000,
                "capabilities": [],
                "snapshot": { "theme_preset": "owo_brass", "config_rev": 1 }
            }),
        ),
        (
            "major3",
            json!({
                "protocol": "owo-ctl",
                "negotiated_protocol_version": "3.0.0",
                "server_protocol_version": "3.0.0",
                "server_min_protocol_version": "3.0.0",
                "daemon_version": "0.3.0",
                "session_id": "ses_0123456789abcdef",
                "max_frame_bytes": MAX_FRAME_BYTES,
                "ping_interval_ms": 15000,
                "idle_timeout_ms": 60000,
                "capabilities": [],
                "snapshot": { "theme_preset": "owo_brass", "config_rev": 1 }
            }),
        ),
        (
            "malform",
            json!({
                "protocol": "owo-ctl",
                "negotiated_protocol_version": "not-semver",
                "server_protocol_version": "2.0.0",
                "server_min_protocol_version": "2.0.0",
                "daemon_version": "0.2.0",
                "session_id": "ses_0123456789abcdef",
                "max_frame_bytes": MAX_FRAME_BYTES,
                "ping_interval_ms": 15000,
                "idle_timeout_ms": 60000,
                "capabilities": [],
                "snapshot": { "theme_preset": "owo_brass", "config_rev": 1 }
            }),
        ),
        (
            "missing",
            json!({
                "protocol": "owo-ctl",
                "server_protocol_version": "2.0.0",
                "server_min_protocol_version": "2.0.0",
                "daemon_version": "0.2.0",
                "session_id": "ses_0123456789abcdef",
                "max_frame_bytes": MAX_FRAME_BYTES,
                "ping_interval_ms": 15000,
                "idle_timeout_ms": 60000,
                "capabilities": [],
                "snapshot": { "theme_preset": "owo_brass", "config_rev": 1 }
            }),
        ),
    ] {
        let dir = TempDirGuard(temp_test_dir(label)?);
        let sock_path = dir.0.join("owod.sock");
        let listener = CtlUnixListener::bind(&sock_path)?;

        let server = thread::spawn(move || -> Result<(), String> {
            let (mut stream, _peer) = listener.accept_verified().map_err(|e| e.to_string())?;
            let env = read_frame(&mut stream, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
            let hello_id = match env {
                Envelope::Req { id, method, .. } if method == "hello" => id,
                other => return Err(format!("expected hello Req, got {other:?}")),
            };
            let Value::Object(res_map) = raw_reply else {
                return Err("reply must be object".into());
            };
            write_frame(
                &mut stream,
                &Envelope::ResOk {
                    id: hello_id,
                    result: res_map,
                },
                MAX_FRAME_BYTES,
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        });

        let mut config = make_test_config(
            sock_path,
            McpPolicy::default(),
            dir.0.join("approvals"),
            Arc::new(Mutex::new(Vec::new())),
            HashSet::new(),
        );
        config.backoff_config = BackoffConfig {
            initial_ms: 500,
            max_ms: 1_000,
            jitter_pct: 5,
        };

        let handle = OwodClientHandle::spawn(config)?;
        server
            .join()
            .map_err(|_| "server panicked")?
            .map_err(std::io::Error::other)?;
        thread::sleep(Duration::from_millis(50));
        assert_eq!(
            handle.state(),
            OwodClientState::Standalone,
            "case {label} must degrade cleanly to Standalone"
        );
        drop(handle);
    }

    Ok(())
}

#[test]
fn lifecycle_capability_advertised_in_hello_and_register() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("lifecap")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let handle = OwodClientHandle::spawn(cfg)?;

    let (stream, peer) = listener.accept_verified()?;
    let mut session = CtlServerSession::new(stream, peer);
    let server_cfg = ServerConfig::default();
    let snapshot = HelloSnapshot {
        theme_preset: CtlThemePreset::OwoBrass,
        config_rev: 1,
    };
    let hello = session.accept_hello(&server_cfg, "ses_0123456789abcdef".into(), snapshot)?;
    assert!(
        hello.capabilities.iter().any(|cap| cap == "lifecycle"),
        "hello capabilities must advertise lifecycle: {:?}",
        hello.capabilities
    );
    let mut stream = session.into_inner();

    let reg_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let (reg_id, reg_params) = match reg_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "register");
            let parsed: RegisterParams = serde_json::from_value(Value::Object(params))?;
            parsed.validate()?;
            (id, parsed)
        }
        other => return Err(format!("expected register Req, got {other:?}").into()),
    };
    assert!(
        reg_params.capabilities.iter().any(|cap| cap == "lifecycle"),
        "register capabilities must advertise lifecycle: {:?}",
        reg_params.capabilities
    );

    let reg_res = RegisterResult {
        registered: true,
        service_id: reg_params.service_id,
        registry_rev: 1,
    };
    let Value::Object(reg_map) = serde_json::to_value(&reg_res)? else {
        return Err("RegisterResult not object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: reg_id,
            result: reg_map,
        },
        MAX_FRAME_BYTES,
    )?;

    drop(stream);
    drop(handle);
    Ok(())
}

#[test]
fn lifecycle_close_windows_closes_surfaces_and_keeps_connection_alive() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("lifecls")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::clone(&recorded),
        HashSet::new(),
    );
    let rec_for_dispatch = Arc::clone(&recorded);
    cfg.dispatcher = Arc::new(move |cmd: ControlCommand| {
        if let Ok(mut guard) = rec_for_dispatch.lock() {
            guard.push(cmd.clone());
        }
        match cmd {
            ControlCommand::CloseUiSurface {
                surface: Some(_),
                all: false,
            } => {
                let mut out = BTreeMap::new();
                out.insert("closed_count".into(), JsonValue::Integer(1));
                out.insert("hidden".into(), JsonValue::Bool(false));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CloseUiSurface {
                surface: None,
                all: true,
            } => {
                let mut out = BTreeMap::new();
                out.insert("closed_count".into(), JsonValue::Integer(3));
                out.insert("hidden".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            _ => Ok(JsonValue::Object(BTreeMap::new())),
        }
    });

    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut stream, _reg, _health) = accept_and_register(&listener)?;
    if let Ok(mut guard) = recorded.lock() {
        guard.clear();
    }

    // Reject invalid params fail-closed without dropping the socket.
    for (req_id, bad_params) in [
        (10, json!({})),
        (11, json!({ "all": false })),
        (12, json!({ "surface": "speak", "all": true })),
        (13, json!({ "surface": "INVALID/SURFACE" })),
        (14, json!({ "all": true, "extra": 1 })),
    ] {
        let Value::Object(map) = bad_params else {
            return Err("expected object".into());
        };
        let res = send_req_and_await_res(&mut stream, req_id, "lifecycle.close_windows", map)?;
        match res {
            Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::InvalidParams),
            other => return Err(format!("expected InvalidParams for id {req_id}, got {other:?}").into()),
        }
    }

    // Close specific surface.
    let Value::Object(surface_map) = json!({ "surface": "speak" }) else {
        return Err("expected object".into());
    };
    let surface_res = send_req_and_await_res(&mut stream, 20, "lifecycle.close_windows", surface_map)?;
    match surface_res {
        Envelope::ResOk { result, .. } => {
            assert_eq!(result.get("closed_count").and_then(Value::as_u64), Some(1));
            assert_eq!(result.get("hidden").and_then(Value::as_bool), Some(false));
        }
        other => return Err(format!("expected ResOk for surface close, got {other:?}").into()),
    }

    // Close all surfaces + hide GPUI windows while keeping process & owod.sock alive.
    let Value::Object(all_map) = json!({ "all": true }) else {
        return Err("expected object".into());
    };
    let all_res = send_req_and_await_res(&mut stream, 21, "lifecycle.close_windows", all_map)?;
    match all_res {
        Envelope::ResOk { result, .. } => {
            assert_eq!(result.get("closed_count").and_then(Value::as_u64), Some(3));
            assert_eq!(result.get("hidden").and_then(Value::as_bool), Some(true));
        }
        other => return Err(format!("expected ResOk for all close, got {other:?}").into()),
    }

    assert_eq!(handle.state(), OwodClientState::Connected);

    // Follow-up RPC proves the owod.sock connection is still alive.
    let prep_params = UpdatePrepareParams {
        target_version: "0.2.0".into(),
        force: None,
    };
    let Value::Object(prep_map) = serde_json::to_value(&prep_params)? else {
        return Err("UpdatePrepareParams not object".into());
    };
    let prep_res = send_req_and_await_res(&mut stream, 22, "update.prepare", prep_map)?;
    assert!(matches!(prep_res, Envelope::ResOk { .. }));

    let cmds = recorded
        .lock()
        .map_err(|_| "recorded lock poisoned")?
        .clone();
    assert_eq!(
        cmds,
        vec![
            ControlCommand::CloseUiSurface {
                surface: Some("speak".into()),
                all: false,
            },
            ControlCommand::CloseUiSurface {
                surface: None,
                all: true,
            },
        ]
    );

    drop(stream);
    drop(handle);
    Ok(())
}

#[test]
fn lifecycle_quit_flushes_ack_before_teardown_delay_and_exit() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("lifequit")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let quit_dispatched = Arc::new(AtomicBool::new(false));
    let teardown_executed = Arc::new(AtomicBool::new(false));

    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    let dispatched_clone = Arc::clone(&quit_dispatched);
    let teardown_clone = Arc::clone(&teardown_executed);
    cfg.dispatcher = Arc::new(move |cmd: ControlCommand| {
        if cmd == ControlCommand::Quit {
            dispatched_clone.store(true, Ordering::SeqCst);
            // Mirror CockpitShell's 50 ms CONTROL_QUIT_FLUSH_DELAY before teardown + cx.quit().
            let flag = Arc::clone(&teardown_clone);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                flag.store(true, Ordering::SeqCst);
            });
            let mut out = BTreeMap::new();
            out.insert("quitting".into(), JsonValue::Bool(true));
            out.insert("accepted".into(), JsonValue::Bool(true));
            out.insert("exiting".into(), JsonValue::Bool(true));
            return Ok(JsonValue::Object(out));
        }
        Ok(JsonValue::Object(BTreeMap::new()))
    });

    let handle = OwodClientHandle::spawn(cfg)?;
    let (mut stream, _reg, _health) = accept_and_register(&listener)?;

    // Reject invalid params without quitting.
    for (req_id, bad_params) in [
        (30, json!({ "reason": "" })),
        (31, json!({ "deadline_ms": 100 })),
        (32, json!({ "unknown": true })),
    ] {
        let Value::Object(map) = bad_params else {
            return Err("expected object".into());
        };
        let res = send_req_and_await_res(&mut stream, req_id, "lifecycle.quit", map)?;
        match res {
            Envelope::ResErr { error, .. } => assert_eq!(error.code, ErrorCode::InvalidParams),
            other => return Err(format!("expected InvalidParams for id {req_id}, got {other:?}").into()),
        }
    }
    assert!(!quit_dispatched.load(Ordering::SeqCst));

    // Valid lifecycle.quit must flush { accepted: true, exiting: true } BEFORE the 50 ms teardown fires.
    let Value::Object(quit_map) = json!({ "reason": "fleet_update", "deadline_ms": 5000 }) else {
        return Err("expected object".into());
    };
    let quit_res = send_req_and_await_res(&mut stream, 40, "lifecycle.quit", quit_map)?;
    let teardown_at_ack = teardown_executed.load(Ordering::SeqCst);
    match quit_res {
        Envelope::ResOk { result, .. } => {
            assert_eq!(result.get("accepted").and_then(Value::as_bool), Some(true));
            assert_eq!(result.get("exiting").and_then(Value::as_bool), Some(true));
        }
        other => return Err(format!("expected ResOk for lifecycle.quit, got {other:?}").into()),
    }
    assert!(quit_dispatched.load(Ordering::SeqCst));
    assert!(
        !teardown_at_ack,
        "ACK-before-exit violated: teardown ran before lifecycle.quit response frame flushed"
    );

    // After CONTROL_QUIT_FLUSH_DELAY elapses, teardown completes cleanly.
    thread::sleep(Duration::from_millis(80));
    assert!(teardown_executed.load(Ordering::SeqCst));

    drop(stream);
    drop(handle);
    Ok(())
}

fn sample_component(
    service_id: &str,
    state: ComponentState,
    cold_start_supported: bool,
) -> ComponentInfo {
    ComponentInfo {
        service_id: service_id.into(),
        display_name: format!("OwO {service_id}"),
        state,
        version: Some("0.1.0".into()),
        pid: (state == ComponentState::Running).then_some(4242),
        cold_start_supported,
        manifest_path: None,
    }
}

fn accept_hello_and_register_only(
    listener: &CtlUnixListener,
) -> TestResult<(UnixStream, RegisterParams)> {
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
    Ok((stream, reg_params))
}

fn finish_subscribe_watch_and_health(
    stream: &mut UnixStream,
    initial_snapshot: Vec<StateEntry>,
) -> TestResult<HealthReportParams> {
    let sub_env = read_frame(stream, MAX_FRAME_BYTES)?;
    let (sub_id, sub_params) = match sub_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "event.subscribe");
            let parsed: EventSubscribeParams = serde_json::from_value(Value::Object(params))?;
            assert_eq!(parsed.topics, vec![SPEAK_EVENT_SUBSCRIPTION_TOPIC]);
            (id, parsed)
        }
        other => return Err(format!("expected event.subscribe Req, got {other:?}").into()),
    };
    let sub_res = EventSubscribeResult {
        subscribed: sub_params.topics,
    };
    let Value::Object(sub_map) = serde_json::to_value(&sub_res)? else {
        return Err("EventSubscribeResult did not serialize to object".into());
    };
    write_frame(
        stream,
        &Envelope::ResOk {
            id: sub_id,
            result: sub_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let watch_env = read_frame(stream, MAX_FRAME_BYTES)?;
    let watch_id = match watch_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "state.watch");
            let parsed: StateWatchParams = serde_json::from_value(Value::Object(params))?;
            parsed.validate()?;
            id
        }
        other => return Err(format!("expected state.watch Req, got {other:?}").into()),
    };
    let watch_res = StateWatchResult {
        subscribed: true,
        snapshot: initial_snapshot,
    };
    let Value::Object(watch_map) = serde_json::to_value(&watch_res)? else {
        return Err("StateWatchResult did not serialize to object".into());
    };
    write_frame(
        stream,
        &Envelope::ResOk {
            id: watch_id,
            result: watch_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let health_env = read_frame(stream, MAX_FRAME_BYTES)?;
    match health_env {
        Envelope::Notify { method, params, .. } => {
            assert_eq!(method, "health.report");
            Ok(serde_json::from_value::<HealthReportParams>(Value::Object(
                params,
            ))?)
        }
        other => Err(format!("expected health.report Notify, got {other:?}").into()),
    }
}

#[test]
fn launchd_socket_activation_peer_policy_accepts_pid_1_and_halts_non_pid_1_root() {
    assert!(is_launchd_socket_activation_peer(0, 1));
    assert!(!is_launchd_socket_activation_peer(0, 2));
    assert!(!is_launchd_socket_activation_peer(0, 0));
    assert!(!is_launchd_socket_activation_peer(0, -1));
    assert!(!is_launchd_socket_activation_peer(501, 1));
    assert!(!is_launchd_socket_activation_peer(501, 501));

    assert!(is_security_halt_error(&CtlError::PeerUidMismatch {
        peer_uid: 0,
        expected_uid: 501,
    }));
    assert!(is_security_halt_error(&CtlError::PeerAuth(
        "rejected INVALID_AUDIT_TOKEN".into(),
    )));

    let default_cfg = OwodClientConfig::with_defaults(
        Arc::new(McpPolicy::default),
        Arc::new(UiHeartbeat::new_now()),
        Arc::new(|| None),
        Arc::new(Mutex::new(McpApprovalQueue::new())),
        None,
        Arc::new(|_| Ok(JsonValue::Null)),
    );
    assert!(
        default_cfg.auto_start_installed_components,
        "OwodClientConfig::with_defaults must enable auto_start_installed_components for GUI startup"
    );
}

#[test]
fn select_auto_start_components_filters_stopped_cold_start_non_mux_only() {
    let components = vec![
        sample_component("mux", ComponentState::Stopped, true),
        sample_component("speak", ComponentState::Stopped, true),
        sample_component("brain", ComponentState::Running, true),
        sample_component("legacy", ComponentState::Stopped, false),
        sample_component("buddies", ComponentState::Stopped, true),
    ];
    assert_eq!(
        select_auto_start_components(&components),
        vec!["speak".to_owned(), "buddies".to_owned()]
    );
}

#[test]
fn auto_start_starts_stopped_cold_start_non_mux_once_and_skips_on_reconnect() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("autostrt")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    cfg.auto_start_installed_components = true;
    let handle = OwodClientHandle::spawn(cfg)?;

    let (mut stream, _reg) = accept_hello_and_register_only(&listener)?;

    // Expect component.list with { "include_stopped": true }.
    let list_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let list_id = match list_env {
        Envelope::Req { id, method, params } => {
            assert_eq!(method, "component.list");
            let parsed: ComponentListParams = serde_json::from_value(Value::Object(params))?;
            assert!(parsed.include_stopped);
            id
        }
        other => return Err(format!("expected component.list Req, got {other:?}").into()),
    };
    let list_res = ComponentListResult {
        components: vec![
            sample_component("mux", ComponentState::Stopped, true),
            sample_component("speak", ComponentState::Stopped, true),
            sample_component("brain", ComponentState::Running, true),
            sample_component("legacy", ComponentState::Stopped, false),
            sample_component("buddies", ComponentState::Stopped, true),
        ],
    };
    let Value::Object(list_map) = serde_json::to_value(&list_res)? else {
        return Err("ComponentListResult did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: list_id,
            result: list_map,
        },
        MAX_FRAME_BYTES,
    )?;

    // Expect component.start ONLY for speak and buddies (in order).
    let mut started_ids = Vec::new();
    for expected_id in ["speak", "buddies"] {
        let start_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
        let (start_req_id, parsed) = match start_env {
            Envelope::Req { id, method, params } => {
                assert_eq!(method, "component.start");
                let parsed: ComponentStartParams = serde_json::from_value(Value::Object(params))?;
                (id, parsed)
            }
            other => return Err(format!("expected component.start Req, got {other:?}").into()),
        };
        assert_eq!(parsed.service_id, expected_id);
        started_ids.push(parsed.service_id.clone());
        let start_res = ComponentActionResult {
            service_id: parsed.service_id,
            state: ComponentState::Running,
            pid: Some(7777),
            previous_state: Some(ComponentState::Stopped),
        };
        let Value::Object(start_map) = serde_json::to_value(&start_res)? else {
            return Err("ComponentActionResult did not serialize to object".into());
        };
        write_frame(
            &mut stream,
            &Envelope::ResOk {
                id: start_req_id,
                result: start_map,
            },
            MAX_FRAME_BYTES,
        )?;
    }
    assert_eq!(started_ids, vec!["speak", "buddies"]);

    let _health = finish_subscribe_watch_and_health(&mut stream, Vec::new())?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    assert!(handle.is_state_watch_subscribed());

    // Trigger hub.draining so the same OwodClientHandle reconnects.
    let drain = HubDrainingParams {
        target_version: "0.2.0".into(),
        reason: HubDrainingReason::SelfUpdate,
        deadline_ms: 2_000,
        reconnect_after_ms: 40,
        handoff_mode: HubHandoffMode::LaunchdFd,
    };
    let Value::Object(drain_map) = serde_json::to_value(&drain)? else {
        return Err("HubDrainingParams did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::Notify {
            method: "hub.draining".into(),
            seq: None,
            ts_ms: Some(current_epoch_ms()),
            params: drain_map,
        },
        MAX_FRAME_BYTES,
    )?;
    drop(stream);

    // Reconnect: after hello + register, client MUST go straight to event.subscribe
    // (NOT component.list or component.start).
    let (mut stream2, _reg2) = accept_hello_and_register_only(&listener)?;
    let _health2 = finish_subscribe_watch_and_health(&mut stream2, Vec::new())?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;

    drop(stream2);
    drop(handle);
    Ok(())
}

#[test]
fn auto_start_disabled_skips_component_list_and_start() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("noautost")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::new(Mutex::new(Vec::new())),
        HashSet::new(),
    );
    cfg.auto_start_installed_components = false;
    let handle = OwodClientHandle::spawn(cfg)?;

    // accept_and_register asserts event.subscribe immediately follows register (no component.list).
    let (stream, _reg, _health) = accept_and_register(&listener)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    assert!(handle.is_state_watch_subscribed());

    drop(stream);
    drop(handle);
    Ok(())
}

#[test]
fn auto_start_per_component_errors_continue_and_preserve_session_health() -> TestResult {
    let dir = TempDirGuard(temp_test_dir("autostrte")?);
    let sock_path = dir.0.join("owod.sock");
    let listener = CtlUnixListener::bind(&sock_path)?;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = make_test_config(
        sock_path,
        McpPolicy::default(),
        dir.0.join("approvals"),
        Arc::clone(&recorded),
        HashSet::new(),
    );
    cfg.auto_start_installed_components = true;
    let handle = OwodClientHandle::spawn(cfg)?;

    let (mut stream, _reg) = accept_hello_and_register_only(&listener)?;

    let list_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
    let list_id = match list_env {
        Envelope::Req { id, method, .. } => {
            assert_eq!(method, "component.list");
            id
        }
        other => return Err(format!("expected component.list Req, got {other:?}").into()),
    };
    let list_res = ComponentListResult {
        components: vec![
            sample_component("alpha", ComponentState::Stopped, true),
            sample_component("beta", ComponentState::Stopped, true),
            sample_component("gamma", ComponentState::Stopped, true),
            sample_component("delta", ComponentState::Stopped, true),
            sample_component("epsilon", ComponentState::Stopped, true),
        ],
    };
    let Value::Object(list_map) = serde_json::to_value(&list_res)? else {
        return Err("ComponentListResult did not serialize to object".into());
    };
    write_frame(
        &mut stream,
        &Envelope::ResOk {
            id: list_id,
            result: list_map,
        },
        MAX_FRAME_BYTES,
    )?;

    let responses: [(&str, Option<ErrorCode>); 5] = [
        ("alpha", Some(ErrorCode::PolicyDenied)),
        ("beta", Some(ErrorCode::ApprovalRequired)),
        ("gamma", Some(ErrorCode::Unavailable)),
        ("delta", Some(ErrorCode::Timeout)),
        ("epsilon", None),
    ];
    for (expected_id, err_code) in responses {
        let start_env = read_frame(&mut stream, MAX_FRAME_BYTES)?;
        let (req_id, parsed) = match start_env {
            Envelope::Req { id, method, params } => {
                assert_eq!(method, "component.start");
                let parsed: ComponentStartParams = serde_json::from_value(Value::Object(params))?;
                (id, parsed)
            }
            other => return Err(format!("expected component.start Req, got {other:?}").into()),
        };
        assert_eq!(parsed.service_id, expected_id);
        let reply = match err_code {
            Some(code) => Envelope::ResErr {
                id: req_id,
                error: ErrorObject::new(code, format!("simulated {expected_id} failure")),
            },
            None => {
                let start_res = ComponentActionResult {
                    service_id: parsed.service_id,
                    state: ComponentState::Running,
                    pid: Some(9001),
                    previous_state: Some(ComponentState::Stopped),
                };
                let Value::Object(map) = serde_json::to_value(&start_res)? else {
                    return Err("ComponentActionResult did not serialize to object".into());
                };
                Envelope::ResOk {
                    id: req_id,
                    result: map,
                }
            }
        };
        write_frame(&mut stream, &reply, MAX_FRAME_BYTES)?;
    }

    // Session MUST proceed cleanly to event.subscribe, state.watch, health.report, and theme.set.
    let mut payload = Map::new();
    payload.insert("active".into(), Value::Bool(true));
    let snapshot_entries = vec![StateEntry {
        service_id: "epsilon".into(),
        key: "status".into(),
        summary_state: Some(SummaryState::Idle),
        payload,
        updated_at_unix_ms: current_epoch_ms(),
    }];
    let _health = finish_subscribe_watch_and_health(&mut stream, snapshot_entries)?;
    wait_for_state(&handle, &OwodClientState::Connected, Duration::from_secs(3))?;
    assert!(handle.is_state_watch_subscribed());
    assert!(
        !handle.ecosystem_state_snapshot().is_empty(),
        "state.watch snapshot must populate after per-component component.start errors"
    );

    let theme_params = ThemeSetParams {
        preset: CtlThemePreset::Nord,
        follow_system: None,
        accent_hex: None,
        generation: Some(1),
        blake3: None,
    };
    let Value::Object(theme_map) = serde_json::to_value(&theme_params)? else {
        return Err("ThemeSetParams did not serialize to object".into());
    };
    let theme_res = send_req_and_await_res(&mut stream, 50, "theme.set", theme_map)?;
    assert!(matches!(theme_res, Envelope::ResOk { .. }));
    let recorded_guard = recorded.lock().map_err(|_| "recorded commands lock poisoned")?;
    assert!(recorded_guard.iter().any(|cmd| matches!(
        cmd,
        ControlCommand::SetTheme {
            preset: Some(ThemePreset::Nord),
            ..
        }
    )));
    drop(recorded_guard);

    drop(stream);
    drop(handle);
    Ok(())
}
