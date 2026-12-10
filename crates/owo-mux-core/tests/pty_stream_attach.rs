use std::error::Error;
use std::sync::{Arc, Mutex};

use owo_mux_core::{
    CockpitRuntime, Host, HostId, HostKind, MAX_SHARE_PEER_LABEL_CHARS, PtyStreamAttachRequest,
    PtyStreamEvent, PtyStreamFrame, PtyStreamHub, PtyStreamMode, SessionId, SessionShareMode,
    SimSessionBackend, SimTerminalBackend, TerminalSize,
    encode_control_pty_stream_attach_request, parse_control_pty_stream_attach_request,
    parse_pty_stream_frame, serialize_session_payload,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const VALID_APPROVAL_ID: &str = "apr_0123456789abcdef0123456789abcdef";

fn test_host() -> Host {
    Host {
        id: HostId::new("local"),
        label: "Local".into(),
        kind: HostKind::Local,
        is_lid_safe: false,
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

#[test]
fn session_share_mode_sanitizes_bounds_and_formats_badge_text() -> TestResult {
    assert_eq!(SessionShareMode::None.badge_text(), None);
    assert_eq!(
        SessionShareMode::Watch { peer_label: None }
            .badge_text()
            .as_deref(),
        Some("SHARED: WATCH")
    );
    assert_eq!(
        SessionShareMode::Watch {
            peer_label: Some("alice".into()),
        }
        .badge_text()
        .as_deref(),
        Some("SHARED: WATCH · alice")
    );
    assert_eq!(
        SessionShareMode::Drive { peer_label: None }
            .badge_text()
            .as_deref(),
        Some("SHARED: DRIVE")
    );
    assert_eq!(
        SessionShareMode::Drive {
            peer_label: Some("bob".into()),
        }
        .badge_text()
        .as_deref(),
        Some("SHARED: DRIVE · bob")
    );

    assert_eq!(SessionShareMode::sanitize_peer_label("   \t\r\n  "), None);
    assert_eq!(
        SessionShareMode::sanitize_peer_label("  alice\x1b[31m\n\tdev  ").as_deref(),
        Some("alice[31m dev")
    );

    let long = "a".repeat(MAX_SHARE_PEER_LABEL_CHARS + 20);
    let bounded = SessionShareMode::sanitize_peer_label(&long)
        .ok_or("non-empty label should sanitize to Some")?;
    assert_eq!(bounded.chars().count(), MAX_SHARE_PEER_LABEL_CHARS);
    Ok(())
}

#[test]
fn parse_control_pty_stream_attach_request_validates_fields_purely() -> TestResult {
    let req = PtyStreamAttachRequest {
        session_id: SessionId::new(7),
        mode: PtyStreamMode::Watch,
        approval_id: VALID_APPROVAL_ID.into(),
        peer_label: Some("  alice\x07  smith  ".into()),
    };
    let wire = encode_control_pty_stream_attach_request(42, &req);
    let (_, parsed) = parse_control_pty_stream_attach_request(&wire)
        .ok_or("method should match ctl/pty_stream_attach")?
        .map_err(|(_, err)| err)?;
    assert_eq!(parsed.session_id, SessionId::new(7));
    assert_eq!(parsed.mode, PtyStreamMode::Watch);
    assert_eq!(parsed.approval_id, VALID_APPROVAL_ID);
    assert_eq!(parsed.peer_label.as_deref(), Some("alice smith"));

    let other_method =
        r#"{"jsonrpc":"2.0","id":1,"method":"ctl/watch_stage","params":{"session_id":1}}"#;
    assert!(parse_control_pty_stream_attach_request(other_method).is_none());

    let bad_approval = r#"{"jsonrpc":"2.0","id":2,"method":"ctl/pty_stream_attach","params":{"session_id":1,"mode":"watch","approval_id":"apr_NOTHEX"}}"#;
    assert!(
        parse_control_pty_stream_attach_request(bad_approval)
            .ok_or("method matches")?
            .is_err()
    );

    let bad_mode = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"ctl/pty_stream_attach","params":{{"session_id":1,"mode":"admin","approval_id":"{VALID_APPROVAL_ID}"}}}}"#
    );
    assert!(
        parse_control_pty_stream_attach_request(&bad_mode)
            .ok_or("method matches")?
            .is_err()
    );

    let unknown_key = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"ctl/pty_stream_attach","params":{{"session_id":1,"mode":"drive","approval_id":"{VALID_APPROVAL_ID}","extra":true}}}}"#
    );
    assert!(
        parse_control_pty_stream_attach_request(&unknown_key)
            .ok_or("method matches")?
            .is_err()
    );
    Ok(())
}

#[test]
fn pty_stream_frame_roundtrips_all_four_ndjson_variants() -> TestResult {
    let frames = [
        PtyStreamFrame::Output {
            bytes: b"\x1b[32mhello\x1b[0m\r\n".to_vec(),
        },
        PtyStreamFrame::Resize {
            cols: 120,
            rows: 40,
        },
        PtyStreamFrame::Stdin {
            bytes: b"ls -la\n".to_vec(),
        },
        PtyStreamFrame::Error {
            code: "stdin_forbidden".into(),
            message: "stdin is rejected in watch mode".into(),
        },
    ];
    for frame in frames {
        let line = frame.to_ndjson_line();
        let decoded = parse_pty_stream_frame(&line)?;
        assert_eq!(decoded, frame);
    }

    assert!(parse_pty_stream_frame(r#"{"type":"resize","cols":0,"rows":24}"#).is_err());
    assert!(parse_pty_stream_frame(r#"{"type":"unknown"}"#).is_err());
    Ok(())
}

#[test]
fn runtime_streams_initial_size_host_resizes_output_tap_and_drops_slow_subscribers() -> TestResult {
    let mut runtime = CockpitRuntime::new(
        test_host(),
        SimSessionBackend::new(),
        test_size(90, 30)?,
        |size| Ok(SimTerminalBackend::new(size)),
    );
    let session_id = runtime.spawn_local_session("shell".into(), None)?;
    let hub = runtime.pty_stream_hub();

    let mode_events = Arc::new(Mutex::new(Vec::<(SessionId, SessionShareMode)>::new()));
    let mode_events_cb = Arc::clone(&mode_events);
    hub.set_share_mode_listener(Arc::new(move |sid, mode| {
        if let Ok(mut guard) = mode_events_cb.lock() {
            guard.push((sid, mode));
        }
    }));

    let (sub, initial_size) = hub
        .subscribe(session_id, PtyStreamMode::Watch, Some("alice".into()), None)
        .ok_or("live session should allow subscribe")?;
    assert_eq!(initial_size, test_size(90, 30)?);
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Watch {
            peer_label: Some("alice".into()),
        }
    );

    runtime.set_session_share_mode(
        session_id,
        SessionShareMode::Watch {
            peer_label: Some("alice".into()),
        },
    )?;
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or("session exists")?;
    let payload = serialize_session_payload(session, Some(session_id), None);
    let share_obj = payload
        .as_object()
        .and_then(|o| o.get("share_mode"))
        .and_then(|v| v.as_object())
        .ok_or("share_mode object present")?;
    assert_eq!(
        share_obj.get("mode").and_then(|v| v.as_str()),
        Some("watch")
    );
    assert_eq!(
        share_obj.get("peer_label").and_then(|v| v.as_str()),
        Some("alice")
    );

    runtime.resize_session(session_id, test_size(132, 42)?)?;
    assert_eq!(
        sub.try_recv()?,
        PtyStreamEvent::Resize {
            cols: 132,
            rows: 42
        }
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"hello from pty\r\n".to_vec())?;
    runtime.pump_events_at(100)?;
    assert_eq!(
        sub.try_recv()?,
        PtyStreamEvent::Output(b"hello from pty\r\n".to_vec())
    );

    assert!(sub.update_mode(PtyStreamMode::Drive, Some("alice".into())));
    assert_eq!(
        hub.effective_share_mode(session_id),
        SessionShareMode::Drive {
            peer_label: Some("alice".into()),
        }
    );

    drop(sub);
    assert_eq!(hub.effective_share_mode(session_id), SessionShareMode::None);

    let recorded = mode_events.lock().map_err(|_| "lock poisoned")?;
    assert_eq!(recorded.last(), Some(&(session_id, SessionShareMode::None)));
    Ok(())
}

#[test]
fn slow_subscriber_is_dropped_without_stalling_fast_subscriber_or_publisher() -> TestResult {
    let hub = Arc::new(PtyStreamHub::with_capacity(2));
    let session_id = SessionId::new(1);
    hub.register_session(session_id, test_size(80, 24)?);

    let (slow_sub, _) = hub
        .subscribe(session_id, PtyStreamMode::Watch, Some("slow".into()), None)
        .ok_or("slow subscribe")?;
    let (fast_sub, _) = hub
        .subscribe(session_id, PtyStreamMode::Watch, Some("fast".into()), None)
        .ok_or("fast subscribe")?;

    for index in 0..5u8 {
        hub.publish_output(session_id, &[index]);
        assert_eq!(fast_sub.try_recv()?, PtyStreamEvent::Output(vec![index]));
    }

    assert!(slow_sub.was_dropped_for_backpressure());
    let mut drained = Vec::new();
    while let Ok(ev) = slow_sub.try_recv() {
        drained.push(ev);
    }
    assert_eq!(drained.len(), 2);
    assert!(slow_sub.try_recv().is_err());

    drop(fast_sub);
    assert_eq!(hub.effective_share_mode(session_id), SessionShareMode::None);
    Ok(())
}
