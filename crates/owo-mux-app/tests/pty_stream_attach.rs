use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use owo_mux_app::control_socket::{PtySessionPidProvider, PtyStreamBridge, UnixControlListener};
use owo_mux_app::owod_client::EchoSuppressor;
use owo_mux_core::{
    ActivePtyPidSnapshot, JsonValue, MAX_PTY_STREAM_FRAME_BYTES, McpPolicy, McpPolicyTier,
    PtyStreamAttachRequest, PtyStreamFrame, PtyStreamHub, PtyStreamMode, SessionId,
    SessionShareMode, TerminalSize, UiHeartbeat, current_epoch_ms,
    encode_control_pty_stream_attach_request, parse_json, parse_pty_stream_frame,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
type RecordedStdin = Arc<Mutex<Vec<(SessionId, Vec<u8>)>>>;

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> TestResult<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "omx-ps-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o700))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn test_size(cols: u16, rows: u16) -> TestResult<TerminalSize> {
    Ok(TerminalSize::new(
        cols,
        rows,
        u32::from(cols) * 8,
        u32::from(rows) * 16,
    )?)
}

fn write_on_disk_approval(
    approvals_dir: &Path,
    approval_id: &str,
    session_id: SessionId,
    mode: PtyStreamMode,
    status: &str,
    expires_at_epoch_ms: u64,
) -> TestResult {
    let path = approvals_dir.join(format!("{approval_id}.json"));
    let body = format!(
        r#"{{"status":"{status}","expires_at_epoch_ms":{expires_at_epoch_ms},"command":"mux.pty_stream_attach","arguments":{{"mode":"{}","session_id":{}}}}}"#,
        mode.as_str(),
        session_id.raw(),
    );
    fs::write(&path, body)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    Ok(())
}

fn external_pty_provider() -> PtySessionPidProvider {
    Arc::new(|| Some(ActivePtyPidSnapshot::default()))
}

fn inside_pty_provider() -> PtySessionPidProvider {
    let my_pid = std::process::id();
    Arc::new(move || {
        let mut root_pids = HashSet::new();
        root_pids.insert(my_pid);
        let mut session_by_root_pid = HashMap::new();
        session_by_root_pid.insert(my_pid, SessionId::new(1));
        Some(ActivePtyPidSnapshot {
            root_pids,
            session_by_root_pid,
            helper_session_ids: HashSet::new(),
        })
    })
}

fn wait_until(timeout: Duration, predicate: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

fn bind_test_listener(
    dir: &Path,
    allow_orchestrate: bool,
    pty_sessions: PtySessionPidProvider,
    hub: Arc<PtyStreamHub>,
    written_stdin: RecordedStdin,
) -> TestResult<(UnixControlListener, PathBuf, PathBuf)> {
    let socket_path = dir.join("control.sock");
    let approvals_dir = dir.join("approvals");
    fs::create_dir_all(&approvals_dir)?;
    fs::set_permissions(&approvals_dir, Permissions::from_mode(0o700))?;

    let policy = Arc::new(RwLock::new(McpPolicy {
        tier: McpPolicyTier::Allow,
        allow_orchestrate,
        deny_pty_descendants: true,
        verify_peer_token: false,
        prompt_user_staging: false,
    }));
    let bridge = PtyStreamBridge {
        hub,
        write_stdin: Arc::new(move |session_id, bytes| {
            if let Ok(mut guard) = written_stdin.lock() {
                guard.push((session_id, bytes));
            }
            Ok(())
        }),
        approvals_dir: Some(approvals_dir.clone()),
    };
    let listener = UnixControlListener::bind_with_shared_policy_and_pty_stream(
        socket_path.clone(),
        policy,
        Arc::new(UiHeartbeat::new_now()),
        pty_sessions,
        None,
        Some(bridge),
        None,
        Arc::new(Mutex::new(EchoSuppressor::new())),
        None,
        None,
        None,
        false,
        |_cmd| Ok(JsonValue::Null),
    )?;
    Ok((listener, socket_path, approvals_dir))
}

fn read_line_with_timeout(reader: &mut BufReader<UnixStream>) -> TestResult<String> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    assert!(n > 0, "expected non-EOF line from control.sock");
    Ok(line)
}

#[test]
fn pty_stream_attach_enforces_external_origin_allow_orchestrate_and_pillar5_approval() -> TestResult
{
    let temp = TestDir::new("auth-no-orch")?;
    let hub = Arc::new(PtyStreamHub::new());
    let session_id = SessionId::new(1);
    hub.register_session(session_id, test_size(80, 24)?);
    let written = Arc::new(Mutex::new(Vec::new()));

    let (listener_no_orch, sock_no_orch, approvals_dir) = bind_test_listener(
        temp.path(),
        false,
        external_pty_provider(),
        Arc::clone(&hub),
        Arc::clone(&written),
    )?;
    let token_ok = "apr_11111111111111111111111111111111";
    write_on_disk_approval(
        &approvals_dir,
        token_ok,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms() + 60_000,
    )?;

    let mut stream = UnixStream::connect(&sock_no_orch)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let req = encode_control_pty_stream_attach_request(
        1,
        &PtyStreamAttachRequest {
            session_id,
            mode: PtyStreamMode::Watch,
            approval_id: token_ok.into(),
            peer_label: Some("alice".into()),
        },
    );
    writeln!(stream, "{req}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let resp = read_line_with_timeout(&mut reader)?;
    let json = parse_json(resp.trim())?;
    assert!(
        json.as_object().and_then(|o| o.get("error")).is_some(),
        "allow_orchestrate=false must reject pty_stream_attach: {resp}"
    );
    drop(listener_no_orch);

    let temp_inside = TestDir::new("auth-inside")?;
    let (listener_inside, sock_inside, inside_approvals) = bind_test_listener(
        temp_inside.path(),
        true,
        inside_pty_provider(),
        Arc::clone(&hub),
        Arc::clone(&written),
    )?;
    write_on_disk_approval(
        &inside_approvals,
        token_ok,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms() + 60_000,
    )?;
    let mut stream = UnixStream::connect(&sock_inside)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{req}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let resp = read_line_with_timeout(&mut reader)?;
    let json = parse_json(resp.trim())?;
    assert!(
        json.as_object().and_then(|o| o.get("error")).is_some(),
        "non-External peer origin must reject pty_stream_attach: {resp}"
    );
    drop(listener_inside);

    let temp_auth = TestDir::new("auth-tokens")?;
    let (_listener_auth, sock_auth, auth_approvals) = bind_test_listener(
        temp_auth.path(),
        true,
        external_pty_provider(),
        Arc::clone(&hub),
        Arc::clone(&written),
    )?;
    let expired_token = "apr_22222222222222222222222222222222";
    write_on_disk_approval(
        &auth_approvals,
        expired_token,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms().saturating_sub(1_000),
    )?;
    let mismatch_token = "apr_33333333333333333333333333333333";
    write_on_disk_approval(
        &auth_approvals,
        mismatch_token,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms() + 60_000,
    )?;

    let missing_args_token = "apr_55555555555555555555555555555555";
    let missing_args_path = auth_approvals.join(format!("{missing_args_token}.json"));
    fs::write(
        &missing_args_path,
        format!(
            r#"{{"status":"approved","expires_at_epoch_ms":{},"command":"mux.pty_stream_attach"}}"#,
            current_epoch_ms() + 60_000
        ),
    )?;
    fs::set_permissions(&missing_args_path, Permissions::from_mode(0o600))?;

    for (bad_token, mode) in [
        (expired_token, PtyStreamMode::Watch),
        (mismatch_token, PtyStreamMode::Drive),
        (missing_args_token, PtyStreamMode::Watch),
        ("apr_44444444444444444444444444444444", PtyStreamMode::Watch),
    ] {
        let mut stream = UnixStream::connect(&sock_auth)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let bad_req = encode_control_pty_stream_attach_request(
            1,
            &PtyStreamAttachRequest {
                session_id,
                mode,
                approval_id: bad_token.into(),
                peer_label: None,
            },
        );
        writeln!(stream, "{bad_req}")?;
        stream.flush()?;
        let mut reader = BufReader::new(stream);
        let resp = read_line_with_timeout(&mut reader)?;
        let json = parse_json(resp.trim())?;
        assert!(
            json.as_object().and_then(|o| o.get("error")).is_some(),
            "expired/mismatched/missing approval must be rejected: {resp}"
        );
    }
    assert_eq!(hub.effective_share_mode(session_id), SessionShareMode::None);
    Ok(())
}

#[test]
fn pty_stream_attach_watch_drive_elevation_rejections_and_disconnect_autoclear() -> TestResult {
    let temp = TestDir::new("watch-drive")?;
    let hub = Arc::new(PtyStreamHub::new());
    let session_id = SessionId::new(3);
    hub.register_session(session_id, test_size(100, 32)?);
    let written = Arc::new(Mutex::new(Vec::<(SessionId, Vec<u8>)>::new()));

    let (_listener, sock_path, approvals_dir) = bind_test_listener(
        temp.path(),
        true,
        external_pty_provider(),
        Arc::clone(&hub),
        Arc::clone(&written),
    )?;

    let watch_token = "apr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    write_on_disk_approval(
        &approvals_dir,
        watch_token,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms() + 60_000,
    )?;

    let mut stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let attach_line = encode_control_pty_stream_attach_request(
        1,
        &PtyStreamAttachRequest {
            session_id,
            mode: PtyStreamMode::Watch,
            approval_id: watch_token.into(),
            peer_label: Some("alice".into()),
        },
    );
    writeln!(stream, "{attach_line}")?;
    stream.flush()?;

    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let initial_frame = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert_eq!(
        initial_frame,
        PtyStreamFrame::Resize {
            cols: 100,
            rows: 32
        }
    );
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Watch {
            peer_label: Some("alice".into()),
        }
    );

    hub.publish_resize(session_id, test_size(140, 44)?);
    let host_resize = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert_eq!(
        host_resize,
        PtyStreamFrame::Resize {
            cols: 140,
            rows: 44
        }
    );

    hub.publish_output(session_id, b"prompt$ ");
    let output_frame = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert_eq!(
        output_frame,
        PtyStreamFrame::Output {
            bytes: b"prompt$ ".to_vec()
        }
    );

    let big_burst: Vec<u8> = (0..(MAX_PTY_STREAM_FRAME_BYTES + 12_345))
        .map(|i| b'a' + (i % 26) as u8)
        .collect();
    hub.publish_output(session_id, &big_burst);
    let mut reassembled = Vec::new();
    let mut chunk_count = 0usize;
    while reassembled.len() < big_burst.len() {
        let frame = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
        match frame {
            PtyStreamFrame::Output { bytes } => {
                assert!(bytes.len() <= MAX_PTY_STREAM_FRAME_BYTES);
                reassembled.extend_from_slice(&bytes);
                chunk_count += 1;
            }
            other => return Err(format!("expected Output chunk, got {other:?}").into()),
        }
    }
    assert!(chunk_count >= 2);
    assert_eq!(reassembled, big_burst);

    writeln!(
        writer,
        "{}",
        PtyStreamFrame::Stdin {
            bytes: b"rm -rf /\n".to_vec()
        }
        .to_ndjson_line()
    )?;
    writer.flush()?;
    let watch_stdin_err = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert!(
        matches!(
            watch_stdin_err,
            PtyStreamFrame::Error { ref code, .. } if code == "stdin_forbidden"
        ),
        "Watch mode must hard-reject stdin: {watch_stdin_err:?}"
    );
    assert!(written.lock().map_err(|_| "lock poisoned")?.is_empty());

    writeln!(
        writer,
        "{}",
        PtyStreamFrame::Resize { cols: 20, rows: 10 }.to_ndjson_line()
    )?;
    writer.flush()?;
    let resize_err = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert!(
        matches!(
            resize_err,
            PtyStreamFrame::Error { ref code, .. } if code == "resize_forbidden"
        ),
        "Peer resize must be hard-rejected in Watch mode: {resize_err:?}"
    );

    let drive_token = "apr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    write_on_disk_approval(
        &approvals_dir,
        drive_token,
        session_id,
        PtyStreamMode::Drive,
        "approved",
        current_epoch_ms() + 60_000,
    )?;
    let upgrade_line = encode_control_pty_stream_attach_request(
        2,
        &PtyStreamAttachRequest {
            session_id,
            mode: PtyStreamMode::Drive,
            approval_id: drive_token.into(),
            peer_label: Some("alice".into()),
        },
    );
    writeln!(writer, "{upgrade_line}")?;
    writeln!(
        writer,
        "{}",
        PtyStreamFrame::Stdin {
            bytes: b"echo hi\n".to_vec()
        }
        .to_ndjson_line()
    )?;
    writeln!(
        writer,
        "{}",
        PtyStreamFrame::Resize { cols: 50, rows: 20 }.to_ndjson_line()
    )?;
    writer.flush()?;

    let drive_resize_err = parse_pty_stream_frame(&read_line_with_timeout(&mut reader)?)?;
    assert!(
        matches!(
            drive_resize_err,
            PtyStreamFrame::Error { ref code, .. } if code == "resize_forbidden"
        ),
        "Peer resize must still be hard-rejected in Drive mode: {drive_resize_err:?}"
    );
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Drive {
            peer_label: Some("alice".into()),
        }
    );
    assert_eq!(
        written.lock().map_err(|_| "lock poisoned")?.as_slice(),
        &[(session_id, b"echo hi\n".to_vec())]
    );

    drop(writer);
    drop(reader);
    assert!(
        wait_until(Duration::from_secs(2), || {
            hub.effective_share_mode(session_id) == SessionShareMode::None
        }),
        "disconnecting stream must auto-clear SessionShareMode back to None"
    );
    Ok(())
}

#[test]
fn pty_stream_attach_supports_reattach_elevation_replay_rejection_and_backpressure_drop()
-> TestResult {
    let temp = TestDir::new("bp")?;
    let hub = Arc::new(PtyStreamHub::with_capacity(2));
    let session_id = SessionId::new(9);
    hub.register_session(session_id, test_size(80, 24)?);
    let written = Arc::new(Mutex::new(Vec::<(SessionId, Vec<u8>)>::new()));

    let (_listener, sock_path, approvals_dir) = bind_test_listener(
        temp.path(),
        true,
        external_pty_provider(),
        Arc::clone(&hub),
        Arc::clone(&written),
    )?;

    let watch_token = "apr_cccccccccccccccccccccccccccccccc";
    write_on_disk_approval(
        &approvals_dir,
        watch_token,
        session_id,
        PtyStreamMode::Watch,
        "approved",
        current_epoch_ms() + 60_000,
    )?;
    let mut watch_stream = UnixStream::connect(&sock_path)?;
    watch_stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let watch_req = encode_control_pty_stream_attach_request(
        1,
        &PtyStreamAttachRequest {
            session_id,
            mode: PtyStreamMode::Watch,
            approval_id: watch_token.into(),
            peer_label: Some("watcher".into()),
        },
    );
    writeln!(watch_stream, "{watch_req}")?;
    watch_stream.flush()?;
    let mut watch_reader = BufReader::new(watch_stream);
    let _ = parse_pty_stream_frame(&read_line_with_timeout(&mut watch_reader)?)?;

    let mut replay_stream = UnixStream::connect(&sock_path)?;
    replay_stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(replay_stream, "{watch_req}")?;
    replay_stream.flush()?;
    let mut replay_reader = BufReader::new(replay_stream);
    let replay_resp = read_line_with_timeout(&mut replay_reader)?;
    assert!(
        parse_json(replay_resp.trim())?
            .as_object()
            .and_then(|o| o.get("error"))
            .is_some(),
        "single-use approval_id replay must be rejected: {replay_resp}"
    );

    let drive_token = "apr_dddddddddddddddddddddddddddddddd";
    write_on_disk_approval(
        &approvals_dir,
        drive_token,
        session_id,
        PtyStreamMode::Drive,
        "approved",
        current_epoch_ms() + 60_000,
    )?;
    let mut drive_stream = UnixStream::connect(&sock_path)?;
    drive_stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let drive_req = encode_control_pty_stream_attach_request(
        2,
        &PtyStreamAttachRequest {
            session_id,
            mode: PtyStreamMode::Drive,
            approval_id: drive_token.into(),
            peer_label: Some("driver".into()),
        },
    );
    writeln!(drive_stream, "{drive_req}")?;
    drive_stream.flush()?;
    let mut drive_reader = BufReader::new(drive_stream);
    let _ = parse_pty_stream_frame(&read_line_with_timeout(&mut drive_reader)?)?;
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Drive {
            peer_label: Some("driver".into()),
        }
    );

    drop(watch_reader);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Drive {
            peer_label: Some("driver".into()),
        }
    );

    for i in 0..8u8 {
        hub.publish_output(session_id, &[b'A' + i]);
    }
    assert!(
        wait_until(Duration::from_secs(2), || {
            hub.effective_share_mode(session_id) == SessionShareMode::None
        }),
        "slow subscriber evicted for backpressure must auto-clear SessionShareMode to None"
    );

    let mut saw_backpressure = false;
    for _ in 0..10 {
        let mut line = String::new();
        match drive_reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if let Ok(PtyStreamFrame::Error { code, .. }) = parse_pty_stream_frame(&line)
                    && code == "backpressure"
                {
                    saw_backpressure = true;
                    break;
                }
            }
            Err(_) => break,
        }
    }
    assert!(
        saw_backpressure,
        "evicted slow subscriber should receive structured backpressure error frame"
    );
    Ok(())
}
