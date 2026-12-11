use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use owo_mux_app::{
    GhosttyTerminalBackend, LocalPtySessionBackend, LocalSessionBackend, LocalTmuxTransport,
    MultiHostSessionBackend, RemoteConnectionStatus, RemoteTmuxSessionBackend, TmuxTransport,
    TmuxTransportConnection, parse_tmux_version, probe_local_tmux_binary_from,
};
use owo_mux_core::{
    CockpitRuntime, CoreError, Host, HostId, LocalHostConfig, OSC_7501_CAPABILITY_RESPONSE,
    RemoteHostConfig, SILENCE_DEBOUNCE_MS, SessionBackend, SessionId, SessionOutputEvent,
    SessionProcessLiveness, SessionStatus, TerminalSize, encode_pane_modes_query,
};

/// Channel-backed `Read` adapter simulating remote `tmux -C` stdout bytes; an empty chunk signals EOF.
struct ChannelReader {
    rx: Receiver<Vec<u8>>,
    buffer: VecDeque<u8>,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.buffer.is_empty() {
            match self.rx.recv() {
                Ok(chunk) if !chunk.is_empty() => {
                    self.buffer.extend(chunk);
                }
                Ok(_) | Err(_) => return Ok(0),
            }
        }
        let mut count = 0;
        while count < out.len() {
            match self.buffer.pop_front() {
                Some(byte) => {
                    out[count] = byte;
                    count += 1;
                }
                None => break,
            }
        }
        Ok(count)
    }
}

/// Channel-backed `Write` adapter splitting client `tmux -C` stdin writes into newline-terminated command lines.
struct ChannelWriter {
    tx: Sender<String>,
    pending: Vec<u8>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(newline_pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.pending.drain(..=newline_pos).collect();
            let line = String::from_utf8_lossy(&line_bytes).into_owned();
            if self.tx.send(line).is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "fake tmux server closed stdin",
                ));
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Test handle for driving one scripted `TmuxTransportConnection` from the simulated server side.
struct FakeConnectionHandle {
    server_out_tx: Sender<Vec<u8>>,
    client_in_rx: Receiver<String>,
}

impl FakeConnectionHandle {
    /// Injects raw `tmux -C` wire text into the worker's reader thread.
    fn send_wire(&self, wire: &str) {
        let _ = self.server_out_tx.send(wire.as_bytes().to_vec());
    }

    /// Waits up to `timeout` for the next newline-terminated client command written by `RemoteWorker`.
    fn recv_command(&self, timeout: Duration) -> Result<String, CoreError> {
        self.client_in_rx
            .recv_timeout(timeout)
            .map_err(|err| CoreError::backend("fake tmux recv_command", err.to_string()))
    }
}

/// Deterministic `TmuxTransport` test double popping pre-queued `FakeConnectionHandle` streams on each `connect`.
struct ScriptedTransport {
    connections: Arc<Mutex<VecDeque<TmuxTransportConnection>>>,
    connect_count: Arc<Mutex<usize>>,
}

impl ScriptedTransport {
    /// Creates an empty scripted transport paired with a shared `connect` call counter.
    fn new() -> (Self, Arc<Mutex<usize>>) {
        let connect_count = Arc::new(Mutex::new(0));
        (
            Self {
                connections: Arc::new(Mutex::new(VecDeque::new())),
                connect_count: Arc::clone(&connect_count),
            },
            connect_count,
        )
    }

    /// Enqueues one simulated connection and returns its server-side control handle.
    fn push_connection(&self) -> Result<FakeConnectionHandle, CoreError> {
        let (server_out_tx, server_out_rx) = mpsc::channel();
        let (client_in_tx, client_in_rx) = mpsc::channel();
        let shutdown_tx = server_out_tx.clone();
        let conn = TmuxTransportConnection {
            stdin: Box::new(ChannelWriter {
                tx: client_in_tx,
                pending: Vec::new(),
            }),
            stdout: Box::new(ChannelReader {
                rx: server_out_rx,
                buffer: VecDeque::new(),
            }),
            shutdown: Box::new(move || {
                let _ = shutdown_tx.send(Vec::new());
            }),
        };
        self.connections
            .lock()
            .map_err(|_| CoreError::backend("scripted transport", "mutex poisoned"))?
            .push_back(conn);
        Ok(FakeConnectionHandle {
            server_out_tx,
            client_in_rx,
        })
    }
}

impl TmuxTransport for ScriptedTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        if let Ok(mut guard) = self.connect_count.lock() {
            *guard += 1;
        }
        let mut guard = self
            .connections
            .lock()
            .map_err(|_| CoreError::backend("scripted transport", "mutex poisoned"))?;
        guard
            .pop_front()
            .ok_or_else(|| CoreError::backend("scripted transport", "no more connections"))
    }
}

/// Receives the pre-`capture-pane` `TmuxPaneModes` query for `pane_id` and answers it with an empty block.
fn ack_pane_modes_query(conn: &FakeConnectionHandle, pane_id: &str) -> Result<(), CoreError> {
    let cmd = conn.recv_command(Duration::from_secs(2))?;
    let expected = encode_pane_modes_query(pane_id).map_err(CoreError::from)?;
    assert_eq!(cmd, expected);
    conn.send_wire("%begin 1 0 1\n%end 1 0 1\n");
    Ok(())
}

fn make_test_host_config() -> Result<RemoteHostConfig, CoreError> {
    RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox").map_err(CoreError::from)
}

#[test]
fn sim_transport_adopts_panes_handles_pause_reconnect_osc7501_and_pane_dead_status()
-> Result<(), CoreError> {
    let (transport, connect_count) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;

    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");

    let cmd1 = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd1, "refresh-client -f pause-after=5\n");
    conn1.send_wire("%begin 100 2 1\n%end 100 2 1\n");

    let cmd2 = conn1.recv_command(Duration::from_secs(2))?;
    assert!(cmd2.starts_with("list-panes -s -F "));
    conn1.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tclaude\t%0\t/workspace\t0\t\t\t4242\tclaude\n",
        "%end 100 3 1\n",
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline {
        discovered.extend(backend.drain_discovered_panes());
        if !discovered.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].pane.pane_id, "%0");
    assert_eq!(discovered[0].pane.session_name, "existing");

    let session_id = SessionId::new(1);
    let size = TerminalSize::new(100, 30, 8, 16)?;
    backend.adopt_pane(session_id, &discovered[0], size)?;

    let cmd_resize = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_resize, "refresh-client -C @0:100x30\n");
    conn1.send_wire("%begin 101 4 1\n%end 101 4 1\n");

    ack_pane_modes_query(&conn1, "%0")?;
    let cmd_capture = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn1.send_wire("%begin 101 5 1\nprior history line\n%end 101 5 1\n");

    conn1.send_wire("%extended-output %0 0 : \\033]7501;needs_attention\\007prompt\n");
    conn1.send_wire("%pause %0\n");

    ack_pane_modes_query(&conn1, "%0")?;
    let cmd_pause_capture = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_pause_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn1.send_wire("%begin 102 6 1\nsnapshot after pause\n%end 102 6 1\n");

    let cmd_continue = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_continue, "refresh-client -A '%0:continue'\n");
    conn1.send_wire("%begin 102 7 1\n%end 102 7 1\n%continue %0\n");

    backend.write_input(session_id, b"hi\r")?;
    let cmd_keys = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_keys, "send-keys -t %0 -H 68 69 0d\n");
    conn1.send_wire("%begin 103 8 1\n%end 103 8 1\n");

    let disconnect_time = Instant::now();
    conn1.send_wire("%exit\n");
    drop(conn1);

    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    let recon_pause = conn2.recv_command(Duration::from_secs(2))?;
    assert!(
        disconnect_time.elapsed() >= Duration::from_millis(20),
        "expected %exit disconnect to honor reconnect backoff instead of spinning"
    );
    assert_eq!(recon_pause, "refresh-client -f pause-after=5\n");
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");

    let recon_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(recon_list.starts_with("list-panes -s -F "));
    conn2.send_wire(concat!(
        "%begin 200 3 1\n",
        "$0\texisting\t@0\tclaude\t%0\t/workspace\t0\t\t\t4242\tclaude\n",
        "%end 200 3 1\n",
    ));

    let recon_resize = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_resize, "refresh-client -C @0:100x30\n");
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");

    ack_pane_modes_query(&conn2, "%0")?;
    let recon_capture = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn2.send_wire("%begin 200 5 1\nresynced after reconnect\n%end 200 5 1\n");

    conn2.send_wire("%window-renamed @0 claude[dead]\n");
    let dead_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(dead_list.starts_with("list-panes -s -F "));
    conn2.send_wire(concat!(
        "%begin 201 6 1\n",
        "$0\texisting\t@0\tclaude[dead]\t%0\t/workspace\t1\t42\t\t4242\tclaude\n",
        "%end 201 6 1\n",
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut output_bytes = Vec::new();
    let mut observed_exit = None;
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            match event {
                SessionOutputEvent::Output {
                    session_id: id,
                    bytes,
                } if id == session_id => output_bytes.extend_from_slice(&bytes),
                SessionOutputEvent::Exited {
                    session_id: id,
                    exit_code,
                } if id == session_id => observed_exit = Some(exit_code),
                _ => {}
            }
        }
        if observed_exit.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let combined = String::from_utf8_lossy(&output_bytes);
    assert!(combined.contains("prior history line"));
    assert!(combined.contains("\x1b]7501;needs_attention\x07prompt"));
    assert!(combined.contains("\x1b[0m\x1b[3J\x1b[2J\x1b[Hsnapshot after pause"));
    assert!(combined.contains("\x1b[0m\x1b[3J\x1b[2J\x1b[Hresynced after reconnect"));
    assert_eq!(observed_exit, Some(Some(42)));
    assert_eq!(
        backend.connection_status(),
        RemoteConnectionStatus::Connected
    );
    let connects = connect_count
        .lock()
        .map_err(|_| CoreError::backend("connect_count", "poisoned"))?;
    assert_eq!(*connects, 2);
    drop(connects);
    drop(backend);
    Ok(())
}

#[test]
fn multi_host_backend_routes_local_and_sim_remote_sessions_side_by_side() -> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 10 3 1\n",
        "$0\twork\t@0\tzsh\t%0\t/workspace\t0\t\t\t101\tzsh\n",
        "%end 10 3 1\n",
    ));

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(local_host, multi, size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut remote_session_id = None;
    while Instant::now() < deadline {
        if let Some(pane) = runtime
            .session_backend_mut()
            .drain_discovered_panes()
            .into_iter()
            .next()
        {
            let session_id = runtime.adopt_session(
                &pane.host_id,
                pane.display_title(),
                pane.pane.working_directory.clone(),
            )?;
            let viewport = runtime.viewport_size();
            runtime
                .session_backend_mut()
                .adopt_remote_pane(session_id, &pane, viewport)?;
            remote_session_id = Some(session_id);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let remote_session_id =
        remote_session_id.ok_or_else(|| CoreError::backend("test", "pane not discovered"))?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 11 4 1\n%end 11 4 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 11 5 1\nhello remote\n%end 11 5 1\n");

    let local_session_id = runtime.spawn_session(
        &HostId::new("local"),
        "local-sh".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;

    assert_eq!(runtime.controller().sessions().len(), 2);
    runtime.close_session(local_session_id)?;
    runtime.close_session(remote_session_id)?;
    assert!(runtime.controller().sessions().is_empty());
    Ok(())
}

struct TempTmuxServer {
    tmux_bin: String,
    socket_name: String,
}

impl Drop for TempTmuxServer {
    fn drop(&mut self) {
        let _ = Command::new(&self.tmux_bin)
            .args(["-L", &self.socket_name, "kill-server"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

struct LocalTmuxAdoptTransport {
    tmux_bin: String,
    socket_name: String,
}

impl TmuxTransport for LocalTmuxAdoptTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        // Mirrors production `build_remote_tmux_command`: attaches to any pre-existing session on the server!
        let mut child = Command::new(&self.tmux_bin)
            .args([
                "-L",
                &self.socket_name,
                "-f",
                "/dev/null",
                "-u",
                "-C",
                "attach-session",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| CoreError::backend("spawn local tmux -C", err.to_string()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::backend("local tmux stdin", "missing piped stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::backend("local tmux stdout", "missing piped stdout"))?;

        Ok(TmuxTransportConnection {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            shutdown: Box::new(move || {
                let _ = child.kill();
                let _ = child.wait();
            }),
        })
    }
}

fn find_tmux_binary() -> Option<String> {
    for candidate in ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "tmux"] {
        if Command::new(candidate)
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            return Some(candidate.to_string());
        }
    }
    None
}

#[test]
fn real_tmux_integration_adopts_different_named_session_streams_live_output_and_preserves_it()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };

    let socket_name = format!("cb-int-{}", std::process::id());
    let preexisting_session_name = "preexisting-work".to_string();

    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let _cleanup_guard = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    // Pre-create a session whose name DIFFERS from default `owo-mux` BEFORE OwO Mux connects.
    let create_status = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            &preexisting_session_name,
            "/bin/sh",
        ])
        .status()
        .map_err(|err| CoreError::backend("pre-create tmux session", err.to_string()))?;
    assert!(create_status.success());

    let host_config = make_test_host_config()?;
    let transport = LocalTmuxAdoptTransport {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(50),
        Duration::from_millis(200),
    )?;

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime =
        CockpitRuntime::new(local_host, multi, initial_size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut adopted_session_id = None;
    while Instant::now() < deadline {
        if let Some(pane) = runtime
            .session_backend_mut()
            .drain_discovered_panes()
            .into_iter()
            .next()
        {
            let session_id = runtime.adopt_session(
                &pane.host_id,
                pane.display_title(),
                pane.pane.working_directory.clone(),
            )?;
            let viewport_size = runtime.viewport_size();
            runtime
                .session_backend_mut()
                .adopt_remote_pane(session_id, &pane, viewport_size)?;
            adopted_session_id = Some(session_id);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let adopted_session_id = adopted_session_id.ok_or_else(|| {
        CoreError::backend("test", "expected pre-existing tmux session to be adopted")
    })?;

    thread::sleep(Duration::from_millis(150));
    runtime.pump_events()?;
    runtime
        .session_backend_mut()
        .write_input(adopted_session_id, b"printf 'LIVE_%s_OK\\n' ADOPTED\r")?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_adopted_live = false;
    while Instant::now() < deadline {
        runtime.pump_events()?;
        if let Some(text) = runtime.active_visible_text()?
            && text.contains("LIVE_ADOPTED_OK")
        {
            saw_adopted_live = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_adopted_live,
        "expected adopted pre-existing tmux pane to stream live %output"
    );

    let spawned_id = runtime.spawn_session(
        &host_config.id,
        "remote-check".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;
    runtime.resize_viewport(TerminalSize::new(100, 30, 8, 16)?)?;
    runtime.session_backend_mut().write_input(
        spawned_id,
        b"printf '\\033]7501;working\\007CB_%s_REMOTE\\n' TMUX; exit 7\r",
    )?;

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut saw_marker = false;
    let mut saw_error_status = false;
    while Instant::now() < deadline {
        runtime.pump_events()?;
        if let Some(text) = runtime.active_visible_text()?
            && text.contains("CB_TMUX_REMOTE")
        {
            saw_marker = true;
        }
        if runtime
            .controller()
            .session(spawned_id)
            .is_some_and(|session| session.status == SessionStatus::Error)
        {
            saw_error_status = true;
        }
        if saw_marker && saw_error_status {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }

    assert!(
        saw_marker,
        "expected remote tmux pane output CB_TMUX_REMOTE"
    );
    assert!(
        saw_error_status,
        "expected remote pane exit code 7 to transition Session to SessionStatus::Error"
    );

    runtime.close_session(adopted_session_id)?;
    drop(runtime);
    let still_alive = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "has-session",
            "-t",
            &preexisting_session_name,
        ])
        .status()
        .map_err(|err| CoreError::backend("check tmux has-session", err.to_string()))?;
    assert!(
        still_alive.success(),
        "expected pre-existing tmux session to survive adopted close and local backend drop"
    );
    Ok(())
}

#[test]
fn remote_tmux_propagates_pane_current_path_updates_through_multi_host_into_runtime()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 10 3 1\n",
        "$0\twork\t@0\tzsh\t%0\t/workspace\t0\t\t\t101\tzsh\n",
        "%end 10 3 1\n",
    ));

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(local_host, multi, size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut remote_session_id = None;
    while Instant::now() < deadline {
        if let Some(pane) = runtime
            .session_backend_mut()
            .drain_discovered_panes()
            .into_iter()
            .next()
        {
            let session_id = runtime.adopt_session(
                &pane.host_id,
                pane.display_title(),
                pane.pane.working_directory.clone(),
            )?;
            let viewport = runtime.viewport_size();
            runtime
                .session_backend_mut()
                .adopt_remote_pane(session_id, &pane, viewport)?;
            remote_session_id = Some(session_id);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let remote_session_id =
        remote_session_id.ok_or_else(|| CoreError::backend("test", "pane not discovered"))?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 11 4 1\n%end 11 4 1\n");
    ack_pane_modes_query(&conn, "%0")?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 11 5 1\nhello remote\n%end 11 5 1\n");

    runtime.pump_events_at(100)?;
    assert_eq!(
        runtime
            .controller()
            .session(remote_session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/workspace")
    );

    conn.send_wire("%window-renamed @0 owo-mux\n");
    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.starts_with("list-panes -s -F "));
    conn.send_wire(concat!(
        "%begin 12 6 1\n",
        "$0\twork\t@0\towo-mux\t%0\t/workspace/owo-mux\t0\t\t\t101\tzsh\n",
        "%end 12 6 1\n",
    ));

    let cwd_deadline = Instant::now() + Duration::from_secs(2);
    let mut now_ms = 1_100_u64;
    let mut updated = false;
    while Instant::now() < cwd_deadline {
        now_ms = now_ms.saturating_add(1_000);
        let _ = runtime.pump_events_at(now_ms)?;
        if runtime
            .controller()
            .session(remote_session_id)
            .and_then(|s| s.working_directory.as_deref())
            == Some("/workspace/owo-mux")
        {
            updated = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        updated,
        "expected remote pane_current_path update to propagate into CockpitRuntime"
    );
    assert_eq!(
        runtime
            .session_backend()
            .session_working_directory(remote_session_id)
            .as_deref(),
        Some("/workspace/owo-mux")
    );

    runtime.close_session(remote_session_id)?;
    assert_eq!(
        runtime
            .session_backend()
            .session_working_directory(remote_session_id),
        None
    );
    Ok(())
}

#[test]
fn remote_tmux_spawn_forwards_title_tilde_cwd_and_default_shell_args() -> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 3 1\n%end 10 3 1\n");

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(local_host, multi, size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let (spawn_tx, spawn_rx) = mpsc::channel();
    let responder = thread::spawn(move || -> Result<String, CoreError> {
        let cmd = conn.recv_command(Duration::from_secs(3))?;
        conn.send_wire(concat!(
            "%begin 11 4 1\n",
            "$0\towo-mux\t@2\tagy-devbox\t%5\t/home/user/projects\t0\t\t\t999\tzsh\n",
            "%end 11 4 1\n",
        ));
        let _ = conn.recv_command(Duration::from_secs(2));
        conn.send_wire("%begin 11 5 1\n%end 11 5 1\n");
        let _ = conn.recv_command(Duration::from_secs(2));
        conn.send_wire("%begin 11 6 1\n%end 11 6 1\n");
        let _ = spawn_tx.send(cmd.clone());
        Ok(cmd)
    });

    let session_id = runtime.spawn_session(
        &host_config.id,
        "agy-devbox".into(),
        None,
        vec!["-lic".into(), "agy; exec zsh -l".into()],
        Some("~/Office".into()),
    )?;
    let sent_cmd = spawn_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|err| CoreError::backend("receive scripted new-window cmd", err.to_string()))?;
    let _ = responder
        .join()
        .map_err(|_| CoreError::backend("responder thread", "panicked"))??;

    assert!(
        sent_cmd.contains(" -n 'agy-devbox'"),
        "expected remote new-window to pass -n title, got: {sent_cmd:?}"
    );
    assert!(
        sent_cmd.contains(" -c ~/'Office'"),
        "expected remote new-window to encode ~/ cwd for remote expansion, got: {sent_cmd:?}"
    );
    assert!(
        sent_cmd.ends_with(
            " -- 'exec \"${SHELL:-/bin/zsh}\" '\\''-lic'\\'' '\\''agy; exec zsh -l'\\'''\n"
        ),
        "expected program: None + args to launch remote login shell, got: {sent_cmd:?}"
    );

    runtime.close_session(session_id)?;
    Ok(())
}

#[test]
fn multi_host_backend_forwards_local_session_liveness_into_runtime_layer2() -> Result<(), CoreError>
{
    let local_host = Host::local(HostId::new("devbox"), "Dev Box");
    let multi = MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime =
        CockpitRuntime::new(local_host, multi, initial_size, GhosttyTerminalBackend::new);

    let session_id = runtime.spawn_session(
        &HostId::new("devbox"),
        "lic-local".into(),
        Some("/bin/zsh".into()),
        vec!["-fic".into(), "/bin/sleep 0.4; exec /bin/zsh -f -i".into()],
        Some("/tmp".into()),
    )?;
    runtime.set_window_focused(false)?;

    let busy_deadline = Instant::now() + Duration::from_secs(5);
    let mut now_ms = 0_u64;
    let mut saw_busy = false;
    while Instant::now() < busy_deadline {
        now_ms = now_ms.saturating_add(500);
        let _ = runtime.pump_events_at(now_ms)?;
        if runtime
            .session_backend()
            .session_liveness(session_id)
            .is_some_and(|liveness| liveness.foreground_job_active)
        {
            saw_busy = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_busy,
        "expected MultiHostSessionBackend to forward active local liveness during sleep"
    );
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Running)
    );

    let idle_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_idle = false;
    while Instant::now() < idle_deadline {
        now_ms = now_ms.saturating_add(500);
        let _ = runtime.pump_events_at(now_ms)?;
        if runtime
            .session_backend()
            .session_liveness(session_id)
            .is_some_and(|liveness| !liveness.foreground_job_active)
        {
            saw_idle = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_idle,
        "expected MultiHostSessionBackend to forward idle local liveness after exec zsh"
    );

    now_ms = now_ms.saturating_add(SILENCE_DEBOUNCE_MS + 1_000);
    let _ = runtime.pump_events_at(now_ms)?;
    assert_eq!(
        runtime.controller().session(session_id).map(|s| s.status),
        Some(SessionStatus::Stopped),
        "expected unfocused `-lic \"...; exec zsh\"` session to settle to Stopped after command exit"
    );

    runtime.close_session(session_id)?;
    Ok(())
}

#[test]
fn real_tmux_integration_sets_window_title_expands_tilde_cwd_and_runs_default_shell_args()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };
    let Ok(home_raw) = std::env::var("HOME") else {
        return Ok(());
    };
    // Target a real subdirectory under `$HOME` (`~/Library` on macOS) so a broken `-c`
    // that silently falls back to `$HOME` cannot produce a false pass.
    let library_dir = std::path::Path::new(&home_raw).join("Library");
    let (tilde_cwd, expected_cwd) = if library_dir.is_dir() {
        let canonical = std::fs::canonicalize(&library_dir)
            .map_err(|err| CoreError::backend("canonicalize ~/Library", err.to_string()))?
            .to_string_lossy()
            .into_owned();
        ("~/Library".to_string(), canonical)
    } else {
        let canonical = std::fs::canonicalize(&home_raw)
            .map_err(|err| CoreError::backend("canonicalize HOME", err.to_string()))?
            .to_string_lossy()
            .into_owned();
        ("~/.".to_string(), canonical)
    };

    let socket_name = format!("cb-int-parity-{}", std::process::id());
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let _cleanup_guard = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let create_status = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "parity-base",
            "-c",
            "/tmp",
            "/bin/sh",
        ])
        .status()
        .map_err(|err| CoreError::backend("pre-create parity tmux session", err.to_string()))?;
    assert!(create_status.success());

    let host_config = make_test_host_config()?;
    let transport = LocalTmuxAdoptTransport {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(50),
        Duration::from_millis(200),
    )?;

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime =
        CockpitRuntime::new(local_host, multi, initial_size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let handshake_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < handshake_deadline {
        if !runtime
            .session_backend_mut()
            .drain_discovered_panes()
            .is_empty()
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let spawned_id = runtime.spawn_session(
        &host_config.id,
        "agy-parity".into(),
        None,
        vec![
            "-c".into(),
            "printf 'CB_TMUX_PWD=%s\\n' \"$(pwd -P)\"; sleep 2".into(),
        ],
        Some(tilde_cwd),
    )?;

    let output_deadline = Instant::now() + Duration::from_secs(5);
    let expected_marker = format!("CB_TMUX_PWD={expected_cwd}");
    let mut saw_marker = false;
    while Instant::now() < output_deadline {
        runtime.pump_events()?;
        if let Some(text) = runtime.active_visible_text()?
            && text.contains(&expected_marker)
        {
            saw_marker = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_marker,
        "expected remote tmux default-shell args + ~/ cwd to output {expected_marker:?}, got {:?}",
        runtime.active_visible_text()?
    );

    let windows_output = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "list-windows",
            "-t",
            "parity-base",
            "-F",
            "#{window_name}",
        ])
        .output()
        .map_err(|err| CoreError::backend("list-windows", err.to_string()))?;
    let window_names = String::from_utf8_lossy(&windows_output.stdout);
    assert!(
        window_names.lines().any(|name| name == "agy-parity"),
        "expected tmux window named `agy-parity`, found: {window_names:?}"
    );

    runtime.close_session(spawned_id)?;
    Ok(())
}

#[test]
fn remote_and_multi_host_backends_expose_session_tmux_pane_id_for_adopted_and_spawned_panes()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let _pause_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    let _list_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\towo-mux\t@0\twork\t%3\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 100 3 1\n",
    ));

    let local_host_id = HostId::new("local");
    let mut multi =
        MultiHostSessionBackend::new(local_host_id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline {
        let synced = multi.synced_remote_host_ids();
        discovered.extend(multi.drain_discovered_panes());
        if !discovered.is_empty() && synced.contains(&host_config.id) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(multi.synced_remote_host_ids(), vec![host_config.id.clone()]);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].pane.pane_id, "%3");

    let adopted_id = SessionId::new(10);
    let size = TerminalSize::new(80, 24, 8, 16)?;
    multi.adopt_remote_pane(adopted_id, &discovered[0], size)?;
    assert_eq!(
        multi.session_tmux_pane_id(adopted_id).as_deref(),
        Some("%3")
    );

    let _resize_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    ack_pane_modes_query(&conn, "%3")?;
    let _capture_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 5 1\n%end 101 5 1\n");

    let spawned_id = SessionId::new(11);
    let spawn_conn_out = conn.server_out_tx.clone();
    let spawn_thread = thread::spawn(move || -> Result<(), CoreError> {
        let new_win_cmd = conn.recv_command(Duration::from_secs(2))?;
        assert!(new_win_cmd.starts_with("new-window "));
        let _ = spawn_conn_out.send(
            concat!(
                "%begin 102 6 1\n",
                "$0\towo-mux\t@1\tnew-win\t%9\t/workspace\t0\t\t\t5151\tzsh\n",
                "%end 102 6 1\n",
            )
            .as_bytes()
            .to_vec(),
        );
        let _remain_cmd = conn.recv_command(Duration::from_secs(2))?;
        let _ = spawn_conn_out.send(b"%begin 102 7 1\n%end 102 7 1\n".to_vec());
        let _resize_cmd = conn.recv_command(Duration::from_secs(2))?;
        let _ = spawn_conn_out.send(b"%begin 102 8 1\n%end 102 8 1\n".to_vec());
        Ok(())
    });

    multi.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id: spawned_id,
        host_id: host_config.id.clone(),
        title: Some("spawned".into()),
        program: None,
        args: Vec::new(),
        working_directory: None,
        initial_size: size,
        extra_env: Default::default(),
    })?;
    spawn_thread
        .join()
        .map_err(|_| CoreError::backend("join spawn responder", "thread panicked"))??;

    assert_eq!(
        multi.session_tmux_pane_id(spawned_id).as_deref(),
        Some("%9")
    );
    assert_eq!(multi.session_tmux_pane_id(SessionId::new(999)), None);

    multi.close_session(adopted_id)?;
    assert_eq!(multi.session_tmux_pane_id(adopted_id), None);
    Ok(())
}

#[test]
fn multi_host_backend_exposes_remote_connection_status_per_host() -> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    let local_host_id = HostId::new("local");
    let mut multi =
        MultiHostSessionBackend::new(local_host_id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    assert_eq!(multi.remote_connection_status(&local_host_id), None);
    assert_eq!(
        multi.remote_connection_status(&HostId::new("missing")),
        None
    );

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 3 1\n%end 10 3 1\n");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed = None;
    while Instant::now() < deadline {
        observed = multi.remote_connection_status(&host_config.id);
        if observed == Some(RemoteConnectionStatus::Connected) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(observed, Some(RemoteConnectionStatus::Connected));
    Ok(())
}

#[test]
fn local_tmux_version_parser_and_candidate_probe_enforce_minimum_3_2() -> Result<(), CoreError> {
    assert_eq!(parse_tmux_version("tmux 3.2\n"), Some((3, 2)));
    assert_eq!(parse_tmux_version("tmux 3.2a\n"), Some((3, 2)));
    assert_eq!(parse_tmux_version("tmux 3.8"), Some((3, 8)));
    assert_eq!(parse_tmux_version("tmux next-3.5\n"), Some((3, 5)));
    assert_eq!(parse_tmux_version("tmux 3.1c\n"), Some((3, 1)));
    assert_eq!(parse_tmux_version("tmux master\n"), None);
    assert_eq!(parse_tmux_version("not tmux"), None);

    let candidates = ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "tmux"];
    let (picked, version) = probe_local_tmux_binary_from(&candidates, |bin| match bin {
        "/opt/homebrew/bin/tmux" => Err(CoreError::backend("probe", "not found")),
        "/usr/local/bin/tmux" => Ok("tmux 3.1c\n".to_string()),
        "tmux" => Ok("tmux 3.2a\n".to_string()),
        _ => Err(CoreError::backend("probe", "unexpected")),
    })?;
    assert_eq!(picked, "tmux");
    assert_eq!(version, (3, 2));

    let too_old = probe_local_tmux_binary_from(&candidates, |bin| match bin {
        "/opt/homebrew/bin/tmux" => Ok("tmux 3.1c\n".to_string()),
        _ => Err(CoreError::backend("probe", "enoent")),
    });
    match too_old {
        Err(CoreError::BackendFailure { message, .. }) => {
            assert!(
                message.contains("3.1") && message.contains("3.2"),
                "expected version-too-old diagnostic to survive trailing ENOENT, got: {message}"
            );
        }
        other => {
            return Err(CoreError::backend(
                "test",
                format!("expected version-too-old error, got {other:?}"),
            ));
        }
    }

    let all_missing =
        probe_local_tmux_binary_from(&candidates, |_| Err(CoreError::backend("probe", "enoent")));
    assert!(matches!(all_missing, Err(CoreError::BackendFailure { .. })));
    Ok(())
}

#[test]
fn sim_local_tmux_configures_isolated_server_tracks_liveness_kills_adopted_on_close_and_detaches()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let local_config = LocalHostConfig::new(HostId::new("local"), "Local")?;
    let local_backend = RemoteTmuxSessionBackend::with_local_transport(
        &local_config,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;
    let mut multi = MultiHostSessionBackend::with_local_backend(
        local_config.id.clone(),
        LocalSessionBackend::Tmux(local_backend),
    );
    assert!(multi.uses_local_tmux());

    conn.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let mut startup_cmds = Vec::new();
    for seq in 2..=9_u64 {
        let cmd = conn.recv_command(Duration::from_secs(2))?;
        startup_cmds.push(cmd.clone());
        if cmd.starts_with("list-panes ") {
            conn.send_wire(&format!(
                "%begin 100 {seq} 1\n$0\towo-mux-local\t@0\tzsh\t%0\t/home/user\t0\t\t\t4100\tclaude\n%end 100 {seq} 1\n"
            ));
            break;
        }
        conn.send_wire(&format!("%begin 100 {seq} 1\n%end 100 {seq} 1\n"));
    }
    assert!(
        startup_cmds
            .iter()
            .any(|c| c == "set-option -g allow-passthrough on\n")
    );
    assert!(
        startup_cmds
            .iter()
            .any(|c| c == "set-option -s default-terminal tmux-256color\n")
    );
    assert!(
        startup_cmds
            .iter()
            .any(|c| c.contains("terminal-features") && c.contains("*:RGB:extkeys"))
    );
    assert!(
        startup_cmds
            .iter()
            .any(|c| c == "set-option -s set-clipboard on\n")
    );
    assert!(
        startup_cmds
            .iter()
            .any(|c| c == "set-option -g history-limit 50000\n")
    );
    assert!(
        startup_cmds
            .iter()
            .any(|c| c == "set-option -g remain-on-exit on\n")
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline {
        discovered.extend(multi.drain_discovered_panes());
        if !discovered.is_empty() && multi.synced_tmux_host_ids().contains(&local_config.id) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].host_id, local_config.id);
    assert_eq!(discovered[0].pane.pane_id, "%0");

    let session_id = SessionId::new(1);
    let size = TerminalSize::new(100, 30, 8, 16)?;
    multi.adopt_pane(session_id, &discovered[0], size)?;
    assert_eq!(
        multi.session_tmux_pane_id(session_id).as_deref(),
        Some("%0")
    );

    let remain_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(remain_cmd, "set-option -p -t %0 remain-on-exit on\n");
    conn.send_wire("%begin 101 10 1\n%end 101 10 1\n");
    let resize_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(resize_cmd, "refresh-client -C @0:100x30\n");
    conn.send_wire("%begin 101 11 1\n%end 101 11 1\n");
    ack_pane_modes_query(&conn, "%0")?;
    let capture_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(capture_cmd, "capture-pane -t %0 -p -e -J -S -\n");
    conn.send_wire("%begin 101 12 1\n%end 101 12 1\n");

    assert_eq!(
        multi.session_liveness(session_id),
        Some(SessionProcessLiveness {
            foreground_job_active: true
        })
    );

    conn.send_wire("%window-renamed @0 zsh\n");
    let poll_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(poll_cmd.starts_with("list-panes "));
    conn.send_wire(concat!(
        "%begin 102 13 1\n",
        "$0\towo-mux-local\t@0\tzsh\t%0\t/home/user\t0\t\t\t4100\t-zsh\n",
        "%end 102 13 1\n",
    ));

    let idle_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < idle_deadline {
        if multi.session_liveness(session_id)
            == Some(SessionProcessLiveness {
                foreground_job_active: false,
            })
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        multi.session_liveness(session_id),
        Some(SessionProcessLiveness {
            foreground_job_active: false
        })
    );

    multi.close_session(session_id)?;
    let kill_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(kill_cmd, "kill-pane -t %0\n");
    conn.send_wire("%begin 103 14 1\n%end 103 14 1\n");
    assert_eq!(multi.session_liveness(session_id), None);

    multi.shutdown_all_tmux_clients();
    let detach_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(detach_cmd, "detach-client\n");
    Ok(())
}

#[test]
fn local_session_backend_falls_back_to_pty_when_disabled_or_start_fails() -> Result<(), CoreError> {
    let disabled_cfg = LocalHostConfig {
        persistent_tmux: false,
        ..Default::default()
    };
    let local_backend = LocalSessionBackend::from_config(&disabled_cfg);
    let multi = MultiHostSessionBackend::with_local_backend(disabled_cfg.id, local_backend);
    assert!(!multi.uses_local_tmux());

    let invalid_cfg = LocalHostConfig {
        persistent_tmux: true,
        tmux_socket: "bad/socket".to_string(),
        ..Default::default()
    };
    let fallback_backend = LocalSessionBackend::from_config(&invalid_cfg);
    let fallback_multi =
        MultiHostSessionBackend::with_local_backend(invalid_cfg.id, fallback_backend);
    assert!(!fallback_multi.uses_local_tmux());
    Ok(())
}

#[test]
fn sim_local_tmux_adopts_dead_panes_on_startup_and_avoids_phantom_resurrection_after_closing_last_pane()
-> Result<(), CoreError> {
    let (transport, connect_count) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;

    let local_config = LocalHostConfig::new(HostId::new("local"), "Local")?;
    let local_backend = RemoteTmuxSessionBackend::with_local_transport(
        &local_config,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;
    let mut multi = MultiHostSessionBackend::with_local_backend(
        local_config.id.clone(),
        LocalSessionBackend::Tmux(local_backend),
    );

    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    for seq in 2..=9_u64 {
        let cmd = conn1.recv_command(Duration::from_secs(2))?;
        if cmd.starts_with("list-panes ") {
            conn1.send_wire(&format!(
                "%begin 100 {seq} 1\n$0\towo-mux-local\t@0\tzsh\t%0\t/home/user\t1\t0\t\t4100\tzsh\n%end 100 {seq} 1\n"
            ));
            break;
        }
        conn1.send_wire(&format!("%begin 100 {seq} 1\n%end 100 {seq} 1\n"));
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline {
        discovered.extend(multi.drain_discovered_panes());
        if !discovered.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);
    assert!(discovered[0].pane.is_dead);

    let session0 = SessionId::new(1);
    let size = TerminalSize::new(80, 24, 8, 16)?;
    multi.adopt_pane(session0, &discovered[0], size)?;
    let _remain = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 10 1\n%end 101 10 1\n");
    let _resize = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 11 1\n%end 101 11 1\n");
    ack_pane_modes_query(&conn1, "%0")?;
    let _capture = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 12 1\n%end 101 12 1\n");

    multi.close_session(session0)?;
    let kill_cmd = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(kill_cmd, "kill-pane -t %0\n");
    conn1.send_wire("%exit\n");
    drop(conn1);

    thread::sleep(Duration::from_millis(120));
    assert!(multi.drain_discovered_panes().is_empty());
    let connects_while_idle = *connect_count
        .lock()
        .map_err(|_| CoreError::backend("connect_count", "poisoned"))?;
    assert_eq!(
        connects_while_idle, 1,
        "expected closing last local pane to stay idle without auto-reconnecting a phantom %0"
    );

    let responder = thread::spawn(move || -> Result<(), CoreError> {
        conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
        let mut saw_list = false;
        let mut saw_new_window = false;
        let mut saw_kill_bootstrap = false;
        for seq in 2..=14_u64 {
            let cmd = conn2.recv_command(Duration::from_secs(2))?;
            if cmd.starts_with("list-panes ") {
                saw_list = true;
                conn2.send_wire(&format!(
                    "%begin 200 {seq} 1\n$0\towo-mux-local\t@0\tzsh\t%0\t/home/user\t0\t\t\t5100\tzsh\n%end 200 {seq} 1\n"
                ));
            } else if cmd.starts_with("new-window ") {
                saw_new_window = true;
                conn2.send_wire(&format!(
                    "%begin 200 {seq} 1\n$0\towo-mux-local\t@1\tnew-tab\t%1\t/home/user\t0\t\t\t5101\tzsh\n%end 200 {seq} 1\n"
                ));
            } else if cmd == "kill-pane -t %0\n" {
                saw_kill_bootstrap = true;
                conn2.send_wire(&format!("%begin 200 {seq} 1\n%end 200 {seq} 1\n"));
            } else {
                conn2.send_wire(&format!("%begin 200 {seq} 1\n%end 200 {seq} 1\n"));
            }
            if saw_list && saw_new_window && saw_kill_bootstrap {
                break;
            }
        }
        assert!(saw_list && saw_new_window && saw_kill_bootstrap);
        Ok(())
    });

    let session1 = SessionId::new(2);
    multi.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id: session1,
        host_id: local_config.id.clone(),
        title: Some("new-tab".into()),
        program: None,
        args: Vec::new(),
        working_directory: None,
        initial_size: size,
        extra_env: Default::default(),
    })?;
    responder
        .join()
        .map_err(|_| CoreError::backend("responder", "panicked"))??;
    let bind_deadline = Instant::now() + Duration::from_secs(5);
    while multi.session_tmux_pane_id(session1).is_none() && Instant::now() < bind_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(multi.session_tmux_pane_id(session1).as_deref(), Some("%1"));
    assert!(multi.drain_discovered_panes().is_empty());
    Ok(())
}

#[test]
fn real_local_tmux_survives_detach_reattach_kills_on_close_tracks_liveness_and_avoids_duplicates()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };
    let socket_name = format!("cb-local-int-{}", std::process::id());
    let session_name = "owo-mux-local-test".to_string();

    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _cleanup_guard = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let mut local_cfg = LocalHostConfig::new(HostId::new("local"), "Local")?;
    local_cfg.tmux_socket = socket_name.clone();
    local_cfg.tmux_session = session_name.clone();

    let transport1 = LocalTmuxTransport::probe_and_connect(&socket_name, &session_name)?;
    let local_tmux1 = RemoteTmuxSessionBackend::with_local_transport(
        &local_cfg,
        transport1,
        Duration::from_millis(50),
        Duration::from_millis(150),
    )?;
    let multi1 = MultiHostSessionBackend::with_local_backend(
        local_cfg.id.clone(),
        LocalSessionBackend::Tmux(local_tmux1),
    );
    let initial_size = TerminalSize::new(90, 26, 8, 16)?;
    let mut runtime1 = CockpitRuntime::new(
        local_cfg.to_host(),
        multi1,
        initial_size,
        GhosttyTerminalBackend::new,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut first_panes = Vec::new();
    while Instant::now() < deadline {
        first_panes.extend(runtime1.session_backend_mut().drain_discovered_panes());
        if !first_panes.is_empty()
            && runtime1
                .session_backend()
                .synced_tmux_host_ids()
                .contains(&local_cfg.id)
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(first_panes.len(), 1);
    let pane0 = first_panes[0].clone();
    let pane0_id = pane0.pane.pane_id.clone();
    let pane0_pid = pane0.pane.pane_pid;

    let session0 = runtime1.adopt_session(
        &pane0.host_id,
        "Main Shell".into(),
        pane0.pane.working_directory.clone(),
    )?;
    let viewport = runtime1.viewport_size();
    runtime1
        .session_backend_mut()
        .adopt_pane(session0, &pane0, viewport)?;
    assert_eq!(
        runtime1
            .session_backend()
            .session_tmux_pane_id(session0)
            .as_deref(),
        Some(pane0_id.as_str())
    );

    let session1 = runtime1.spawn_session(
        &local_cfg.id,
        "Second Tab".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;
    let pane_deadline = Instant::now() + Duration::from_secs(5);
    let pane1_id = loop {
        if let Some(pane_id) = runtime1.session_backend().session_tmux_pane_id(session1) {
            break pane_id;
        }
        if Instant::now() >= pane_deadline {
            return Err(CoreError::backend(
                "test",
                "expected pane id for spawned local tab",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };

    let server_opts = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "show-options", "-s"])
        .output()
        .map_err(|err| CoreError::backend("show-options -s", err.to_string()))?;
    let server_opts_str = String::from_utf8_lossy(&server_opts.stdout);
    assert!(
        server_opts_str.contains("default-terminal tmux-256color"),
        "expected default-terminal tmux-256color, got: {server_opts_str}"
    );
    assert!(
        server_opts_str.contains("set-clipboard on"),
        "expected set-clipboard on, got: {server_opts_str}"
    );
    assert!(
        server_opts_str.contains("*:RGB:extkeys"),
        "expected terminal-features *:RGB:extkeys, got: {server_opts_str}"
    );
    let global_opts = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "show-options", "-g"])
        .output()
        .map_err(|err| CoreError::backend("show-options -g", err.to_string()))?;
    let global_opts_str = String::from_utf8_lossy(&global_opts.stdout);
    assert!(
        global_opts_str.contains("history-limit 50000"),
        "expected history-limit 50000, got: {global_opts_str}"
    );
    let passthrough = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "show-options",
            "-gv",
            "allow-passthrough",
        ])
        .output()
        .map_err(|err| CoreError::backend("show-options allow-passthrough", err.to_string()))?;
    assert_eq!(String::from_utf8_lossy(&passthrough.stdout).trim(), "on");
    let pane0_meta = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "display-message",
            "-p",
            "-t",
            &pane0_id,
            "#{history_limit}\t#{default-terminal}\t#{remain-on-exit}",
        ])
        .output()
        .map_err(|err| CoreError::backend("display-message pane0", err.to_string()))?;
    assert_eq!(
        String::from_utf8_lossy(&pane0_meta.stdout).trim(),
        "50000\ttmux-256color\ton",
        "expected initial pane %0 to inherit history-limit 50000, default-terminal tmux-256color, and remain-on-exit on from creation"
    );

    thread::sleep(Duration::from_millis(150));
    runtime1.pump_events()?;
    runtime1
        .session_backend_mut()
        .write_input(session0, b"printf 'SURVIVED_%s_RESTART\\n' LOCAL\r")?;
    runtime1
        .session_backend_mut()
        .write_input(session1, b"/bin/sleep 0.6\r")?;

    let active_deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_active_liveness = false;
    while Instant::now() < active_deadline {
        runtime1.pump_events()?;
        if runtime1
            .session_backend()
            .session_liveness(session1)
            .is_some_and(|l| l.foreground_job_active)
        {
            saw_active_liveness = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_active_liveness,
        "expected Layer-2 session_liveness to report foreground_job_active during /bin/sleep"
    );

    let idle_deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_idle_liveness = false;
    while Instant::now() < idle_deadline {
        runtime1.pump_events()?;
        if runtime1
            .session_backend()
            .session_liveness(session1)
            .is_some_and(|l| !l.foreground_job_active)
        {
            saw_idle_liveness = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_idle_liveness,
        "expected Layer-2 session_liveness to return to idle after /bin/sleep exited"
    );

    runtime1.session_backend_mut().shutdown_all_tmux_clients();
    drop(runtime1);

    let transport2 = LocalTmuxTransport::probe_and_connect(&socket_name, &session_name)?;
    let local_tmux2 = RemoteTmuxSessionBackend::with_local_transport(
        &local_cfg,
        transport2,
        Duration::from_millis(50),
        Duration::from_millis(150),
    )?;
    let multi2 = MultiHostSessionBackend::with_local_backend(
        local_cfg.id.clone(),
        LocalSessionBackend::Tmux(local_tmux2),
    );
    let mut runtime2 = CockpitRuntime::new(
        local_cfg.to_host(),
        multi2,
        initial_size,
        GhosttyTerminalBackend::new,
    );

    let reattach_deadline = Instant::now() + Duration::from_secs(5);
    let mut reattached_panes = Vec::new();
    while Instant::now() < reattach_deadline {
        reattached_panes.extend(runtime2.session_backend_mut().drain_discovered_panes());
        if reattached_panes.len() >= 2
            && runtime2
                .session_backend()
                .synced_tmux_host_ids()
                .contains(&local_cfg.id)
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reattached_panes.len(), 2);

    let mut reattached_session0 = None;
    let mut reattached_session1 = None;
    for pane in &reattached_panes {
        let sid = runtime2.adopt_session(
            &pane.host_id,
            pane.display_title(),
            pane.pane.working_directory.clone(),
        )?;
        let vp = runtime2.viewport_size();
        runtime2.session_backend_mut().adopt_pane(sid, pane, vp)?;
        if pane.pane.pane_id == pane0_id {
            assert_eq!(pane.pane.pane_pid, pane0_pid);
            reattached_session0 = Some(sid);
        } else if pane.pane.pane_id == pane1_id {
            reattached_session1 = Some(sid);
        }
    }
    let reattached_session0 =
        reattached_session0.ok_or_else(|| CoreError::backend("test", "pane0 did not survive"))?;
    let reattached_session1 =
        reattached_session1.ok_or_else(|| CoreError::backend("test", "pane1 did not survive"))?;

    let replay_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_replayed_marker = false;
    while Instant::now() < replay_deadline {
        runtime2.pump_events()?;
        if runtime2
            .session_visible_text(reattached_session0)?
            .contains("SURVIVED_LOCAL_RESTART")
        {
            saw_replayed_marker = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_replayed_marker,
        "expected scrollback marker SURVIVED_LOCAL_RESTART to replay on reattach"
    );

    runtime2.close_session(reattached_session1)?;
    runtime2.session_backend_mut().shutdown_all_tmux_clients();
    drop(runtime2);

    let list_output = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "list-panes",
            "-s",
            "-t",
            &session_name,
            "-F",
            "#{pane_id}",
        ])
        .output()
        .map_err(|err| CoreError::backend("list-panes verify", err.to_string()))?;
    let remaining_panes: Vec<&str> = std::str::from_utf8(&list_output.stdout)
        .map_err(|err| CoreError::backend("utf8 list-panes", err.to_string()))?
        .lines()
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        remaining_panes,
        vec![pane0_id.as_str()],
        "expected Cmd+W close on re-adopted local pane to kill pane1 while keeping pane0 alive"
    );
    Ok(())
}

#[test]
fn remote_tmux_per_session_channels_prevent_background_flood_from_blocking_active_session()
-> Result<(), CoreError> {
    let (transport, _connects) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let (wakeup_signal, wakeup_rx) = owo_mux_app::wakeup_channel();
    let mut backend = RemoteTmuxSessionBackend::with_transport_options_and_wakeup(
        make_test_host_config()?,
        transport,
        Duration::from_millis(50),
        Duration::from_secs(30),
        owo_mux_app::RemoteTmuxOptions::default(),
        Some(wakeup_signal),
    )?;

    let _pause_cmd = conn.recv_command(Duration::from_secs(2))?;
    let _list_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(
        "%begin 1 1 1\n%end 1 1 1\n\
         %begin 2 2 1\n\
         $0\twork\t@0\tactive\t%0\t/tmp\t0\t\t\t100\tzsh\n\
         $0\twork\t@1\tnoisy\t%1\t/tmp\t0\t\t\t101\tpython\n\
         %end 2 2 1\n",
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut discovered = Vec::new();
    while discovered.len() < 2 && Instant::now() < deadline {
        discovered.extend(backend.drain_discovered_panes());
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 2);

    let active_id = SessionId::new(10);
    let noisy_id = SessionId::new(11);
    let size = TerminalSize::new(80, 24, 8, 16)?;
    for pane in &discovered {
        if pane.pane.pane_id == "%0" {
            backend.adopt_pane(active_id, pane, size)?;
        } else {
            backend.adopt_pane(noisy_id, pane, size)?;
        }
    }

    for cmd_idx in 0..4 {
        let _cmd = conn.recv_command(Duration::from_secs(2))?;
        let seq = cmd_idx + 10;
        conn.send_wire(&format!("%begin {seq} {seq} 1\n%end {seq} {seq} 1\n"));
    }

    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < drain_deadline {
        if backend.poll_events_prioritized(Some(active_id)).is_empty() {
            thread::sleep(Duration::from_millis(20));
            if backend.poll_events_prioritized(Some(active_id)).is_empty() {
                break;
            }
        }
    }
    let _ = wakeup_rx.take_pending();

    let mut flood_wire = String::new();
    for idx in 0..600 {
        flood_wire.push_str(&format!("%output %1 bg_line_{idx:04}\\015\\012\n"));
    }
    flood_wire.push_str("%output %0 ACTIVE_AFTER_FLOOD\\015\\012\n");
    conn.send_wire(&flood_wire);

    let wait_deadline = Instant::now() + Duration::from_secs(3);
    let mut active_out = Vec::new();
    let mut active_was_first = false;
    let mut saw_wakeup = false;
    while Instant::now() < wait_deadline {
        if wakeup_rx.take_pending() {
            saw_wakeup = true;
        }
        let events = backend.poll_events_prioritized(Some(active_id));
        if let Some(SessionOutputEvent::Output { session_id, bytes }) = events.first()
            && *session_id == active_id
            && String::from_utf8_lossy(bytes).contains("ACTIVE_AFTER_FLOOD")
        {
            active_was_first = true;
        }
        for event in events {
            if let SessionOutputEvent::Output { session_id, bytes } = event
                && session_id == active_id
            {
                active_out.extend_from_slice(&bytes);
            }
        }
        if String::from_utf8_lossy(&active_out).contains("ACTIVE_AFTER_FLOOD") && saw_wakeup {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        saw_wakeup,
        "expected remote tmux output to trigger WakeupSignal"
    );
    assert!(
        active_was_first,
        "expected active session %0 to drain first ahead of flooded background pane %1"
    );
    assert!(
        String::from_utf8_lossy(&active_out).contains("ACTIVE_AFTER_FLOOD"),
        "expected active session output not to be dropped by background flood"
    );
    Ok(())
}

#[test]
fn remote_tmux_exposes_foreground_command_and_pane_title_on_adoption_and_live_refresh()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let host_config = make_test_host_config()?;
    let remote_backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(25),
        Duration::from_millis(80),
    )?;

    conn.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    let _pause_cmd = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 200 2 1\n%end 200 2 1\n");
    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.contains("#{pane_title}"));
    conn.send_wire(concat!(
        "%begin 200 3 1\n",
        "$0\towo-mux\t@0\t2.1.74\t%4\t/workspace\t0\t\t\t4242\t2.1.74\t✳ Claude Code\n",
        "%end 200 3 1\n",
    ));

    let local_host = Host::local(HostId::new("local"), "Local");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    let mut discovered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        discovered.extend(multi.drain_discovered_panes());
        if !discovered.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);
    assert_eq!(
        discovered[0].pane.current_command.as_deref(),
        Some("2.1.74")
    );
    assert_eq!(
        discovered[0].pane.pane_title.as_deref(),
        Some("✳ Claude Code")
    );

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(local_host, multi, size, GhosttyTerminalBackend::new);
    runtime.register_host(host_config.to_host())?;

    let adopted_id = runtime.adopt_session(
        &host_config.id,
        discovered[0].display_title(),
        discovered[0].pane.working_directory.clone(),
    )?;
    runtime
        .session_backend_mut()
        .adopt_remote_pane(adopted_id, &discovered[0], size)?;

    assert_eq!(
        runtime
            .session_backend()
            .session_foreground_command(adopted_id)
            .as_deref(),
        Some("2.1.74")
    );
    assert_eq!(
        runtime
            .session_backend()
            .session_pane_title(adopted_id)
            .as_deref(),
        Some("✳ Claude Code")
    );

    runtime.pump_events_detailed_at(100)?;
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|session| session.detected_agent),
        Some(owo_mux_core::DetectedAgentKind::ClaudeCode)
    );

    let mut answered = 0u32;
    let poll_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < poll_deadline {
        if let Ok(cmd) = conn.recv_command(Duration::from_millis(60)) {
            answered += 1;
            let seq = 10 + answered;
            if cmd.starts_with("list-panes ") {
                conn.send_wire(&format!(
                    "%begin 201 {seq} 1\n$0\towo-mux\t@0\tzsh\t%4\t/workspace\t0\t\t\t4242\tzsh\tzsh\n%end 201 {seq} 1\n"
                ));
            } else {
                conn.send_wire(&format!("%begin 201 {seq} 1\n%end 201 {seq} 1\n"));
            }
        }
        runtime.pump_events_detailed_at(100 + u64::from(answered) * 600)?;
        if runtime
            .controller()
            .session(adopted_id)
            .map(|session| session.detected_agent)
            == Some(owo_mux_core::DetectedAgentKind::Shell)
        {
            break;
        }
    }

    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|session| session.detected_agent),
        Some(owo_mux_core::DetectedAgentKind::Shell)
    );

    let mut answered_dead = 0u32;
    let dead_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < dead_deadline {
        if let Ok(cmd) = conn.recv_command(Duration::from_millis(60)) {
            answered_dead += 1;
            let seq = 50 + answered_dead;
            if cmd.starts_with("list-panes ") {
                conn.send_wire(&format!(
                    "%begin 202 {seq} 1\n$0\towo-mux\t@0\tclaude[dead]\t%4\t/workspace\t1\t0\t\t4242\tclaude\t✳ Claude Code\n%end 202 {seq} 1\n"
                ));
            } else {
                conn.send_wire(&format!("%begin 202 {seq} 1\n%end 202 {seq} 1\n"));
            }
        }
        runtime.pump_events_detailed_at(50_000 + u64::from(answered_dead) * 600)?;
        if runtime
            .session_backend()
            .session_foreground_command(adopted_id)
            .is_none()
            && runtime
                .session_backend()
                .session_pane_title(adopted_id)
                .is_none()
        {
            break;
        }
    }
    assert_eq!(
        runtime
            .session_backend()
            .session_foreground_command(adopted_id),
        None
    );
    assert_eq!(
        runtime.session_backend().session_pane_title(adopted_id),
        None
    );
    assert_eq!(
        runtime
            .controller()
            .session(adopted_id)
            .map(|session| session.detected_agent),
        Some(owo_mux_core::DetectedAgentKind::Shell)
    );
    Ok(())
}

#[test]
fn remote_tmux_force_redraw_bounces_resize_resyncs_capture_and_refreshes_metadata()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let mut host_config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    host_config.adopt_existing_sessions = true;

    let mut backend = RemoteTmuxSessionBackend::with_transport(
        host_config,
        transport,
        Duration::from_millis(20),
        Duration::from_secs(60),
    )?;

    let pause_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(pause_cmd.starts_with("refresh-client -f pause-after="));
    conn.send_wire("%begin 300 1 1\n%end 300 1 1\n");

    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.starts_with("list-panes "));
    conn.send_wire(
        "%begin 300 2 1\n$0\towo-mux\t@2\tclaude\t%7\t/workspace\t0\t\t\t5150\tclaude\tClaude Code\n%end 300 2 1\n",
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        if discovered.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(discovered.len(), 1);

    let session_id = SessionId::new(77);
    let target_size = TerminalSize::new(100, 32, 8, 19)?;
    backend.adopt_pane(session_id, &discovered[0], target_size)?;

    let adopt_resize = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(adopt_resize, "refresh-client -C @2:100x32\n");
    conn.send_wire("%begin 300 3 1\n%end 300 3 1\n");

    ack_pane_modes_query(&conn, "%7")?;
    let adopt_capture = conn.recv_command(Duration::from_secs(2))?;
    assert!(adopt_capture.starts_with("capture-pane -t %7 "));
    conn.send_wire("%begin 300 4 1\ninitial line\n%end 300 4 1\n");

    let init_deadline = Instant::now() + Duration::from_secs(2);
    let mut initial_text = String::new();
    while Instant::now() < init_deadline && !initial_text.contains("initial line") {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                initial_text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if !initial_text.contains("initial line") {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        initial_text.contains("initial line"),
        "expected initial capture replay before force redraw, got {initial_text:?}"
    );

    backend.force_redraw_session(session_id, target_size)?;

    let bounce_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(bounce_cmd, "refresh-client -C @2:99x32\n");
    conn.send_wire("%begin 300 5 1\n%end 300 5 1\n");
    conn.send_wire("%output %7 intermediate-bounce-noise\n");

    let restore_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(restore_cmd, "refresh-client -C @2:100x32\n");
    conn.send_wire("%begin 300 6 1\n%end 300 6 1\n");

    ack_pane_modes_query(&conn, "%7")?;
    let resync_capture = conn.recv_command(Duration::from_secs(2))?;
    assert!(resync_capture.starts_with("capture-pane -t %7 "));
    conn.send_wire("%begin 300 7 1\nclean repainted row\n%end 300 7 1\n");

    let replay_deadline = Instant::now() + Duration::from_secs(2);
    let mut replayed = Vec::new();
    while Instant::now() < replay_deadline && replayed.is_empty() {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                replayed.extend_from_slice(&bytes);
            }
        }
        if replayed.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    let replay_text = String::from_utf8_lossy(&replayed);
    assert!(
        !replay_text.contains("intermediate-bounce-noise"),
        "expected intermediate bounce output to stay suppressed until capture-pane completes, got {replay_text:?}"
    );
    assert!(
        replay_text.contains("\x1b[0m\x1b[3J\x1b[2J\x1b[H"),
        "expected full resync clear prefix in replay, got {replay_text:?}"
    );
    assert!(
        replay_text.contains("clean repainted row"),
        "expected captured row in replay, got {replay_text:?}"
    );

    backend.refresh_metadata();
    let refresh_list = conn.recv_command(Duration::from_secs(2))?;
    assert!(refresh_list.starts_with("list-panes "));
    conn.send_wire(
        "%begin 300 8 1\n$0\towo-mux\t@2\tcodex\t%7\t/workspace/owo-mux\t0\t\t\t5150\tcodex\tCodex\n%end 300 8 1\n",
    );

    let meta_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < meta_deadline {
        if backend.session_foreground_command(session_id).as_deref() == Some("codex") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        backend.session_foreground_command(session_id).as_deref(),
        Some("codex")
    );
    assert_eq!(
        backend.session_working_directory(session_id).as_deref(),
        Some("/workspace/owo-mux")
    );
    Ok(())
}

#[test]
fn remote_tmux_resize_cancels_pending_redraw_and_overlapping_captures_stay_suppressed()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let mut host_config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    host_config.adopt_existing_sessions = true;

    let mut backend = RemoteTmuxSessionBackend::with_transport(
        host_config,
        transport,
        Duration::from_millis(20),
        Duration::from_secs(60),
    )?;

    let pause_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(pause_cmd.starts_with("refresh-client -f pause-after="));
    conn.send_wire("%begin 310 1 1\n%end 310 1 1\n");

    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.starts_with("list-panes "));
    conn.send_wire(
        "%begin 310 2 1\n$0\towo-mux\t@4\tbash\t%9\t/tmp\t0\t\t\t6100\tbash\tbash\n%end 310 2 1\n",
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        if discovered.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(discovered.len(), 1);

    let session_id = SessionId::new(88);
    let initial_size = TerminalSize::new(100, 32, 8, 19)?;
    let resized_size = TerminalSize::new(120, 40, 8, 19)?;
    backend.adopt_pane(session_id, &discovered[0], initial_size)?;

    let adopt_resize = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(adopt_resize, "refresh-client -C @4:100x32\n");
    conn.send_wire("%begin 310 3 1\n%end 310 3 1\n");

    ack_pane_modes_query(&conn, "%9")?;
    let adopt_capture = conn.recv_command(Duration::from_secs(2))?;
    assert!(adopt_capture.starts_with("capture-pane -t %9 "));
    conn.send_wire("%begin 310 4 1\ninitial\n%end 310 4 1\n");
    let init_deadline = Instant::now() + Duration::from_secs(2);
    let mut init_text = String::new();
    while Instant::now() < init_deadline && !init_text.contains("initial") {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                init_text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if !init_text.contains("initial") {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        init_text.contains("initial"),
        "expected initial capture before redraw test, got {init_text:?}"
    );

    backend.force_redraw_session(session_id, initial_size)?;
    let bounce_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(bounce_cmd, "refresh-client -C @4:99x32\n");
    conn.send_wire("%begin 310 5 1\n%end 310 5 1\n");

    backend.resize_session(session_id, resized_size)?;
    let explicit_resize = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(explicit_resize, "refresh-client -C @4:120x40\n");
    conn.send_wire("%begin 310 6 1\n%end 310 6 1\n");

    assert!(
        conn.recv_command(Duration::from_millis(150)).is_err(),
        "stale redraw restore/capture must stay cancelled after explicit resize"
    );

    let tiny_size = TerminalSize::new(2, 2, 8, 19)?;
    backend.force_redraw_session(session_id, tiny_size)?;
    backend.force_redraw_session(session_id, tiny_size)?;

    let first_resize = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(first_resize, "refresh-client -C @4:2x2\n");
    let first_modes = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(first_modes, encode_pane_modes_query("%9")?);
    let first_capture = conn.recv_command(Duration::from_secs(2))?;
    assert!(first_capture.starts_with("capture-pane -t %9 "));
    let second_resize = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(second_resize, "refresh-client -C @4:2x2\n");
    let second_modes = conn.recv_command(Duration::from_secs(2))?;
    assert_eq!(second_modes, encode_pane_modes_query("%9")?);
    let second_capture = conn.recv_command(Duration::from_secs(2))?;
    assert!(second_capture.starts_with("capture-pane -t %9 "));

    conn.send_wire("%begin 310 7 1\n%end 310 7 1\n");
    conn.send_wire("%begin 310 8 1\n%end 310 8 1\n");
    conn.send_wire("%begin 310 9 1\nfirst capture\n%end 310 9 1\n");
    conn.send_wire("%output %9 between-overlapping-captures\n");
    conn.send_wire("%begin 310 10 1\n%end 310 10 1\n");
    conn.send_wire("%begin 310 11 1\n%end 310 11 1\n");
    conn.send_wire("%begin 310 12 1\nsecond capture\n%end 310 12 1\n");
    conn.send_wire("%output %9 live-after-second\n");

    let collect_deadline = Instant::now() + Duration::from_secs(2);
    let mut collected = String::new();
    while Instant::now() < collect_deadline && !collected.contains("live-after-second") {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } = event
                && evt_id == session_id
            {
                collected.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if !collected.contains("live-after-second") {
            thread::sleep(Duration::from_millis(10));
        }
    }

    assert!(
        !collected.contains("between-overlapping-captures"),
        "output between overlapping capture-pane syncs must remain suppressed, got {collected:?}"
    );
    assert!(
        collected.contains("second capture") && collected.contains("live-after-second"),
        "expected final capture replay and subsequent live output, got {collected:?}"
    );
    Ok(())
}

#[test]
fn remote_tmux_tracks_unattached_live_panes_and_restores_adopted_pane_to_unattached_on_close()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;

    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 400 1 0\n%end 400 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 400 2 1\n%end 400 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 400 3 1\n",
        "$0\twork\t@0\talpha\t%1\t/workspace/a\t0\t\t\t111\tclaude\n",
        "$0\tkit\t@1\tbeta\t%2\t/workspace/b\t0\t\t\t222\tzsh\n",
        "%end 400 3 1\n",
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline && discovered.len() < 2 {
        discovered.extend(backend.drain_discovered_panes());
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 2);
    assert_eq!(backend.unattached_live_panes().len(), 2);

    let session_id = SessionId::new(1);
    let size = TerminalSize::new(100, 30, 8, 16)?;
    backend.adopt_pane(session_id, &discovered[0], size)?;
    let pane_info = backend.session_pane_info(session_id);
    assert_eq!(
        pane_info
            .as_ref()
            .map(|(entry, adopted)| (entry.pane.pane_id.as_str(), *adopted)),
        Some(("%1", true))
    );
    let remaining_ids: Vec<String> = backend
        .unattached_live_panes()
        .into_iter()
        .map(|entry| entry.pane.pane_id)
        .collect();
    assert_eq!(remaining_ids, vec!["%2".to_string()]);

    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 401 4 1\n%end 401 4 1\n");
    ack_pane_modes_query(&conn, "%1")?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 401 5 1\n%end 401 5 1\n");

    backend.close_session(session_id)?;
    assert_eq!(backend.session_pane_info(session_id), None);
    let after_close_ids: Vec<String> = backend
        .unattached_live_panes()
        .into_iter()
        .map(|entry| entry.pane.pane_id)
        .collect();
    assert!(after_close_ids.contains(&"%1".to_string()));
    assert!(after_close_ids.contains(&"%2".to_string()));

    assert!(
        conn.recv_command(Duration::from_millis(120)).is_err(),
        "closing an adopted remote pane must not send kill-pane"
    );
    Ok(())
}

#[test]
fn local_tmux_probe_with_bootstrap_false_skips_empty_session_and_attaches_existing()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };
    let socket_name = format!("owo-mux-lazy-bootstrap-{}", std::process::id());
    let session_name = "lazy-local";
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _cleanup = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let (transport_idle, connected_idle) =
        LocalTmuxTransport::probe_and_connect_with_bootstrap(&socket_name, session_name, false)?;
    assert!(!connected_idle);
    drop(transport_idle);

    let has_session_after_idle = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "has-session",
            "-t",
            &format!("={session_name}"),
        ])
        .status()
        .map_err(|err| CoreError::backend("has-session", err.to_string()))?;
    assert!(
        !has_session_after_idle.success(),
        "bootstrap_if_missing=false must not spawn an empty local tmux session"
    );

    let started = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            session_name,
        ])
        .status()
        .map_err(|err| CoreError::backend("start existing local session", err.to_string()))?;
    assert!(started.success());

    let (transport_attached, connected_existing) =
        LocalTmuxTransport::probe_and_connect_with_bootstrap(&socket_name, session_name, false)?;
    assert!(connected_existing);
    drop(transport_attached);
    Ok(())
}

#[test]
fn remote_tmux_coalesces_500_line_single_read_burst_without_dropping_or_capture_pane_resync()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 500 1 0\n%end 500 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 500 2 1\n%end 500 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 500 3 1\n",
        "$0\twork\t@0\tzsh\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 500 3 1\n",
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline && discovered.is_empty() {
        discovered.extend(backend.drain_discovered_panes());
        if discovered.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(discovered.len(), 1);

    let session_id = SessionId::new(1);
    let size = TerminalSize::new(100, 30, 8, 16)?;
    backend.adopt_pane(session_id, &discovered[0], size)?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 500 4 1\n%end 500 4 1\n");
    ack_pane_modes_query(&conn, "%0")?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 500 5 1\n%end 500 5 1\n");

    let mut burst_wire = String::with_capacity(500 * 32);
    let mut expected = String::with_capacity(500 * 18);
    for idx in 0..500_usize {
        burst_wire.push_str(&format!("%output %0 burst_line_{idx:03}\\015\\012\n"));
        expected.push_str(&format!("burst_line_{idx:03}\r\n"));
    }
    conn.send_wire(&burst_wire);
    conn.send_wire("%window-renamed @0 synced\n");

    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.starts_with("list-panes "));
    conn.send_wire(concat!(
        "%begin 501 6 1\n",
        "$0\twork\t@0\tsynced\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 501 6 1\n",
    ));

    let resync_check = conn.recv_command(Duration::from_millis(150));
    assert!(
        resync_check.is_err(),
        "500-line burst must not schedule capture-pane resync, got {resync_check:?}"
    );

    let output_chunks: Vec<Vec<u8>> = backend
        .poll_events()
        .into_iter()
        .filter_map(|event| match event {
            SessionOutputEvent::Output {
                session_id: evt_id,
                bytes,
            } if evt_id == session_id => Some(bytes),
            _ => None,
        })
        .collect();
    assert_eq!(output_chunks.len(), 1);
    assert_eq!(String::from_utf8_lossy(&output_chunks[0]), expected);
    assert!(
        backend
            .poll_events()
            .into_iter()
            .all(|evt| !matches!(evt, SessionOutputEvent::Output { .. }))
    );
    Ok(())
}

/// Drains backend output for `session_id` until `needle` appears or two seconds pass.
fn collect_output_until(
    backend: &mut RemoteTmuxSessionBackend,
    session_id: SessionId,
    needle: &str,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut bytes = Vec::new();
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Output {
                session_id: id,
                bytes: chunk,
            } = event
                && id == session_id
            {
                bytes.extend_from_slice(&chunk);
            }
        }
        if String::from_utf8_lossy(&bytes).contains(needle) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `capture-pane` carries no terminal mode or alt-screen state, so resync pipelines `TmuxPaneModes`
/// atomically before `capture-pane` and restores alt-screen, modes, and cursor position (#354, #624).
#[test]
fn sim_transport_restores_full_pane_modes_after_adopt_and_reconnect() -> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;
    let pane_row = "$0\texisting\t@0\tclaude\t%0\t/workspace\t0\t\t\t4242\tclaude\n";
    let query = encode_pane_modes_query("%0").map_err(CoreError::from)?;

    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    assert_eq!(
        conn1.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    conn1.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    assert!(
        conn1
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    conn1.send_wire(&format!("%begin 100 3 1\n{pane_row}%end 100 3 1\n"));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while discovered.is_empty() && Instant::now() < deadline {
        discovered.extend(backend.drain_discovered_panes());
        thread::sleep(Duration::from_millis(10));
    }
    let pane = discovered
        .first()
        .ok_or_else(|| CoreError::backend("test", "no pane discovered"))?;
    let session_id = SessionId::new(1);
    backend.adopt_pane(session_id, pane, TerminalSize::new(100, 30, 8, 16)?)?;

    assert_eq!(
        conn1.recv_command(Duration::from_secs(2))?,
        "refresh-client -C @0:100x30\n"
    );
    conn1.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    assert_eq!(conn1.recv_command(Duration::from_secs(2))?, query);
    assert_eq!(
        conn1.recv_command(Duration::from_secs(2))?,
        "capture-pane -t %0 -p -e -J -S -\n"
    );
    conn1.send_wire("%begin 101 5 1\n1\t4\t2\t0\t1\t1\t1\t0\t1\t0\t1\t0\t1\t0\t30\n%end 101 5 1\n");
    conn1.send_wire("%begin 101 6 1\nadopted screen\n%end 101 6 1\n");
    let adopted = collect_output_until(&mut backend, session_id, "\x1b[3;5H");
    assert!(
        adopted.starts_with("\x1b[?1049h")
            && adopted.contains("adopted screen")
            && adopted.contains("\x1b[?2004h")
            && adopted.contains("\x1b[?1002h")
            && adopted.contains("\x1b[?1006h")
            && adopted.contains("\x1b[?25l")
            && adopted.ends_with("\x1b[3;5H"),
        "adopt replay must enter alt-screen and restore modes + cursor: {adopted:?}"
    );

    conn1.send_wire("%exit\n");
    drop(conn1);
    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");
    assert!(
        conn2
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    conn2.send_wire(&format!("%begin 200 3 1\n{pane_row}%end 200 3 1\n"));
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "refresh-client -C @0:100x30\n"
    );
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");
    assert_eq!(conn2.recv_command(Duration::from_secs(2))?, query);
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "capture-pane -t %0 -p -e -J -S -\n"
    );
    conn2.send_wire("%begin 200 5 1\n0\t0\t1\t1\t0\t0\t0\t0\t0\t0\t0\t0\t1\t0\t30\n%end 200 5 1\n");
    conn2.send_wire("%begin 200 6 1\nreconnected screen\n%end 200 6 1\n");
    let reconnected = collect_output_until(&mut backend, session_id, "\x1b[2;1H");
    assert!(
        reconnected.starts_with("\x1b[?1049l")
            && reconnected.contains("reconnected screen")
            && reconnected.contains("\x1b[?2004l")
            && reconnected.contains("\x1b[?25h")
            && reconnected.ends_with("\x1b[2;1H"),
        "reconnect replay must leave alt-screen and restore normal modes + cursor: {reconnected:?}"
    );
    drop(backend);
    Ok(())
}

#[test]
fn spawn_while_connecting_defers_until_handshake_then_binds_and_replays_input()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    // Wait for initial handshake commands to be written, but do NOT confirm handshake yet.
    assert_eq!(
        conn.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    assert!(
        conn.recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    assert_eq!(
        backend.connection_status(),
        RemoteConnectionStatus::Connecting
    );

    let session_id = SessionId::new(11);
    backend.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id,
        host_id: HostId::new("devbox"),
        title: Some("deferred-mini".into()),
        working_directory: Some("~".into()),
        program: None,
        args: Vec::new(),
        initial_size: TerminalSize::new(100, 30, 8, 16)?,
        extra_env: Default::default(),
    })?;
    backend.write_input(session_id, b"echo ok\n")?;

    // Must not fail immediately with "still connecting" or send new-window before handshake confirms.
    thread::sleep(Duration::from_millis(50));
    assert!(
        backend.poll_events().is_empty(),
        "spawn while Connecting must wait for handshake instead of emitting an immediate error"
    );
    assert!(
        conn.recv_command(Duration::from_millis(50)).is_err(),
        "new-window must not be sent before handshake confirmation"
    );

    // Confirm handshake and answer the two startup commands.
    conn.send_wire("%begin 300 1 0\n%end 300 1 0\n");
    conn.send_wire("%begin 300 2 1\n%end 300 2 1\n");
    conn.send_wire("%begin 300 3 1\n%end 300 3 1\n");

    let new_win = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        new_win.starts_with("new-window -P -F "),
        "expected deferred new-window after handshake, got {new_win:?}"
    );
    conn.send_wire(
        "%begin 300 4 1\n$0\tdev\t@1\tdeferred-mini\t%1\t/home/dev\t0\t\t\t4242\tzsh\thost\n%end 300 4 1\n",
    );

    assert_eq!(
        conn.recv_command(Duration::from_secs(2))?,
        "set-option -p -t %1 remain-on-exit on\n"
    );
    conn.send_wire("%begin 300 5 1\n%end 300 5 1\n");
    assert_eq!(
        conn.recv_command(Duration::from_secs(2))?,
        "refresh-client -C @1:100x30\n"
    );
    conn.send_wire("%begin 300 6 1\n%end 300 6 1\n");

    let replayed_input = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        replayed_input.starts_with("send-keys -t %1 -H "),
        "expected deferred input to replay onto %1, got {replayed_input:?}"
    );
    conn.send_wire("%begin 300 7 1\n%end 300 7 1\n");

    assert_eq!(backend.session_tmux_pane_id(session_id).as_deref(), Some("%1"));
    drop(backend);
    Ok(())
}

#[test]
fn spawn_while_connecting_fails_with_disconnect_reason_when_connection_drops()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    assert_eq!(
        conn.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    assert!(
        conn.recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    assert_eq!(
        backend.connection_status(),
        RemoteConnectionStatus::Connecting
    );

    let session_id = SessionId::new(12);
    backend.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id,
        host_id: HostId::new("devbox"),
        title: Some("dropped-mini".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env: Default::default(),
    })?;

    // Signal EOF on server stream before handshake confirms; reconnect has no second connection
    // so the re-queued deferred spawn fails with the reconnect error.
    conn.send_wire("");
    drop(conn);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut error_message = None;
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id: sid,
                message,
            } = event
                && sid == session_id
            {
                error_message = Some(message);
                break;
            }
        }
        if error_message.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let msg = error_message.ok_or_else(|| {
        CoreError::backend(
            "test",
            "expected SessionOutputEvent::Error when reconnect fails after disconnect",
        )
    })?;
    assert!(
        msg.contains("no more connections") || msg.contains("EOF") || msg.contains("disconnected"),
        "expected reconnect/disconnect reason, got {msg:?}"
    );
    drop(backend);
    Ok(())
}

#[test]
fn spawn_while_reconnecting_includes_last_error_reason() -> Result<(), CoreError> {
    struct AlwaysFailTransport {
        reason: String,
    }
    impl TmuxTransport for AlwaysFailTransport {
        fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
            Err(CoreError::backend("ssh connect", self.reason.clone()))
        }
    }

    let expected_reason = "ssh: connect to host mini port 22: Connection refused";
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        AlwaysFailTransport {
            reason: expected_reason.into(),
        },
        Duration::from_secs(5),
        Duration::from_secs(30),
    )?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if matches!(
            backend.connection_status(),
            RemoteConnectionStatus::Reconnecting {
                last_error: Some(_),
                ..
            }
        ) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(
            backend.connection_status(),
            RemoteConnectionStatus::Reconnecting {
                last_error: Some(_),
                ..
            }
        ),
        "expected Reconnecting with last_error, got {:?}",
        backend.connection_status()
    );

    let session_id = SessionId::new(13);
    backend.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id,
        host_id: HostId::new("devbox"),
        title: Some("mini".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env: Default::default(),
    })?;

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut error_message = None;
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id: sid,
                message,
            } = event
                && sid == session_id
            {
                error_message = Some(message);
                break;
            }
        }
        if error_message.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let err_str = error_message.ok_or_else(|| {
        CoreError::backend(
            "test",
            "expected SessionOutputEvent::Error when Reconnecting wake fails",
        )
    })?;
    assert!(
        err_str.contains(expected_reason),
        "expected spawn error to include Reconnecting last_error {expected_reason:?}, got {err_str:?}"
    );
    drop(backend);
    Ok(())
}

#[test]
fn topology_burst_coalesces_list_panes_to_single_in_flight_and_one_followup()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    assert_eq!(
        conn.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    conn.send_wire("%begin 100 2 1\n%end 100 2 1\n");

    let init_list = conn.recv_command(Duration::from_secs(2))?;
    assert!(init_list.starts_with("list-panes -s -F "));
    conn.send_wire("%begin 100 3 1\n%end 100 3 1\n");

    // Flood 15 topology events while no reply has arrived yet.
    let mut burst = String::new();
    for idx in 1..=5 {
        burst.push_str(&format!("%window-add @{idx}\n"));
        burst.push_str(&format!("%window-renamed @{idx} win-{idx}\n"));
        burst.push_str(&format!("%layout-change @{idx} abcd,80x24,0,0,{idx}\n"));
    }
    conn.send_wire(&burst);

    // Exactly ONE list-panes should be sent while in flight.
    let first_poll = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        first_poll.starts_with("list-panes -s -F "),
        "expected first coalesced list-panes, got {first_poll:?}"
    );
    assert!(
        conn.recv_command(Duration::from_millis(150)).is_err(),
        "must not send a second list-panes while the first is still in flight"
    );

    // Answering the first triggers at most ONE follow-up list-panes.
    conn.send_wire("%begin 100 4 1\n%end 100 4 1\n");
    let followup_poll = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        followup_poll.starts_with("list-panes -s -F "),
        "expected single follow-up list-panes after burst, got {followup_poll:?}"
    );
    assert!(
        conn.recv_command(Duration::from_millis(150)).is_err(),
        "must not send more than one follow-up list-panes"
    );

    // Answering the follow-up leaves the wire quiet.
    conn.send_wire("%begin 100 5 1\n%end 100 5 1\n");
    assert!(
        conn.recv_command(Duration::from_millis(150)).is_err(),
        "expected no further list-panes after follow-up completed"
    );

    let _ = backend.poll_events();
    drop(backend);
    Ok(())
}

#[test]
fn deferred_spawns_requeue_across_disconnect_and_bind_on_reconnect() -> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;

    let mut backend = RemoteTmuxSessionBackend::with_transport(
        make_test_host_config()?,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    assert_eq!(
        conn1.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    assert!(
        conn1
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    assert_eq!(
        backend.connection_status(),
        RemoteConnectionStatus::Connecting
    );

    let session_ids = [SessionId::new(21), SessionId::new(22), SessionId::new(23)];
    for (idx, &sid) in session_ids.iter().enumerate() {
        backend.spawn_session(owo_mux_core::SessionSpawnConfig {
            session_id: sid,
            host_id: HostId::new("devbox"),
            title: Some(format!("requeued-{idx}")),
            working_directory: None,
            program: None,
            args: Vec::new(),
            initial_size: TerminalSize::new(80, 24, 8, 16)?,
            extra_env: Default::default(),
        })?;
    }

    // Drop conn1 before handshake confirms; unsent deferred spawns must NOT fail.
    conn1.send_wire("");
    drop(conn1);

    // conn2 connects and confirms handshake.
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    assert!(
        conn2
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");
    conn2.send_wire("%begin 200 3 1\n%end 200 3 1\n");

    // All 3 deferred spawns flush onto conn2 in FIFO order.
    for idx in 1..=3 {
        let new_win = conn2.recv_command(Duration::from_secs(2))?;
        assert!(
            new_win.starts_with("new-window -P -F "),
            "expected re-queued new-window #{idx}, got {new_win:?}"
        );
    }
    for idx in 1..=3 {
        let cmd_no = 3 + idx;
        conn2.send_wire(&format!(
            "%begin 200 {cmd_no} 1\n$0\tdev\t@{idx}\trequeued\t%{idx}\t/home/dev\t0\t\t\t42{idx}\tzsh\thost\n%end 200 {cmd_no} 1\n"
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id,
                message,
            } = event
            {
                return Err(CoreError::backend(
                    "test",
                    format!("unexpected error for session {session_id:?}: {message}"),
                ));
            }
        }
        if session_ids
            .iter()
            .all(|&sid| backend.session_tmux_pane_id(sid).is_some())
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        backend.session_tmux_pane_id(session_ids[0]).as_deref(),
        Some("%1")
    );
    assert_eq!(
        backend.session_tmux_pane_id(session_ids[1]).as_deref(),
        Some("%2")
    );
    assert_eq!(
        backend.session_tmux_pane_id(session_ids[2]).as_deref(),
        Some("%3")
    );
    drop(backend);
    Ok(())
}

#[test]
fn reconcile_panes_suppresses_discovery_while_spawning_and_polls_on_drain() -> Result<(), CoreError>
{
    let (transport2, _) = ScriptedTransport::new();
    let conn2 = transport2.push_connection()?;
    let mut host_config2 = make_test_host_config()?;
    host_config2.adopt_existing_sessions = true;

    let mut backend2 = RemoteTmuxSessionBackend::with_transport(
        host_config2,
        transport2,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn2.send_wire("%begin 400 1 0\n%end 400 1 0\n");
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "refresh-client -f pause-after=5\n"
    );
    conn2.send_wire("%begin 400 2 1\n%end 400 2 1\n");
    assert!(
        conn2
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );
    conn2.send_wire("%begin 400 3 1\n%end 400 3 1\n");

    // Trigger a list-panes first so it sits ahead of new-window in pending_commands.
    conn2.send_wire("%window-add @99\n");
    assert!(
        conn2
            .recv_command(Duration::from_secs(2))?
            .starts_with("list-panes -s -F ")
    );

    let sid2 = SessionId::new(32);
    backend2.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id: sid2,
        host_id: HostId::new("devbox"),
        title: Some("spawning-win-2".into()),
        working_directory: None,
        program: None,
        args: Vec::new(),
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env: Default::default(),
    })?;
    assert!(
        conn2
            .recv_command(Duration::from_secs(2))?
            .starts_with("new-window -P -F ")
    );

    // Answer the in-flight list-panes WHILE `spawning` is non-empty, listing both %1 and %99.
    conn2.send_wire(concat!(
        "%begin 400 4 1\n",
        "$0\tdev\t@1\tspawning-win-2\t%1\t/home/dev\t0\t\t\t4201\tzsh\thost\n",
        "$0\tdev\t@99\texisting\t%99\t/home/dev\t0\t\t\t4299\tzsh\thost\n",
        "%end 400 4 1\n",
    ));
    thread::sleep(Duration::from_millis(80));
    assert!(
        backend2.drain_discovered_panes().is_empty(),
        "must suppress discovered_tx announcements while spawning is non-empty"
    );

    // Now answer new-window with %1, draining `spawning`.
    conn2.send_wire(
        "%begin 400 5 1\n$0\tdev\t@1\tspawning-win-2\t%1\t/home/dev\t0\t\t\t4201\tzsh\thost\n%end 400 5 1\n",
    );
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "set-option -p -t %1 remain-on-exit on\n"
    );
    conn2.send_wire("%begin 400 6 1\n%end 400 6 1\n");
    assert_eq!(
        conn2.recv_command(Duration::from_secs(2))?,
        "refresh-client -C @1:80x24\n"
    );
    conn2.send_wire("%begin 400 7 1\n%end 400 7 1\n");

    // Draining `spawning` must trigger a list-panes refresh.
    let drain_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(
        drain_list.starts_with("list-panes -s -F "),
        "expected list-panes after spawning drained, got {drain_list:?}"
    );
    conn2.send_wire(concat!(
        "%begin 400 8 1\n",
        "$0\tdev\t@1\tspawning-win-2\t%1\t/home/dev\t0\t\t\t4201\tzsh\thost\n",
        "$0\tdev\t@99\texisting\t%99\t/home/dev\t0\t\t\t4299\tzsh\thost\n",
        "%end 400 8 1\n",
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut discovered = Vec::new();
    while Instant::now() < deadline {
        discovered.extend(backend2.drain_discovered_panes());
        if !discovered.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1, "expected only %99 to be discovered");
    assert_eq!(discovered[0].pane.pane_id, "%99");
    assert_eq!(backend2.session_tmux_pane_id(sid2).as_deref(), Some("%1"));

    drop(backend2);
    Ok(())
}

#[test]
fn real_tmux_integration_spawns_15_concurrent_sessions_and_binds_all_cleanly()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };
    let Ok(home_raw) = std::env::var("HOME") else {
        return Ok(());
    };

    let socket_name = format!("cb-int-burst15-{}", std::process::id());
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let _cleanup_guard = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let create_status = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "burst15-base",
            "-c",
            &home_raw,
            "/bin/sh",
        ])
        .status()
        .map_err(|err| CoreError::backend("pre-create burst15 tmux session", err.to_string()))?;
    assert!(create_status.success());

    let mut host_config = make_test_host_config()?;
    host_config.adopt_existing_sessions = true;
    let transport = LocalTmuxAdoptTransport {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(50),
        Duration::from_millis(200),
    )?;

    // Wait for initial handshake & bootstrap pane discovery so we test the live burst path.
    let handshake_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < handshake_deadline {
        if backend.connection_status() == RemoteConnectionStatus::Connected
            && backend.has_completed_initial_sync()
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(backend.connection_status(), RemoteConnectionStatus::Connected);
    let _ = backend.drain_discovered_panes();

    let remote_host = host_config.to_host();
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut session_ids = Vec::with_capacity(15);
    for idx in 0..15 {
        let sid = SessionId::new(100 + idx as u64);
        let spawn_cmd = owo_mux_app::build_agent_spawn_command(
            "sleep",
            &["10".to_string()],
            Some(home_raw.clone()),
            &remote_host,
            "/bin/zsh",
        );
        backend.spawn_session(owo_mux_core::SessionSpawnConfig {
            session_id: sid,
            host_id: host_config.id.clone(),
            title: Some(format!("burst-{idx}")),
            working_directory: spawn_cmd.working_directory,
            program: spawn_cmd.program,
            args: spawn_cmd.args,
            initial_size,
            extra_env: Default::default(),
        })?;
        session_ids.push(sid);
    }

    let bind_deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < bind_deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id,
                message,
            } = event
            {
                return Err(CoreError::backend(
                    "burst15",
                    format!("session {session_id:?} failed during 15-session burst: {message}"),
                ));
            }
        }
        if session_ids
            .iter()
            .all(|&sid| backend.session_tmux_pane_id(sid).is_some())
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let mut bound_panes = std::collections::HashSet::new();
    for &sid in &session_ids {
        let pane_id = backend.session_tmux_pane_id(sid).ok_or_else(|| {
            CoreError::backend("burst15", format!("session {sid:?} did not bind a pane"))
        })?;
        assert!(
            bound_panes.insert(pane_id.clone()),
            "duplicate pane_id {pane_id} bound during 15-session burst"
        );
    }
    assert_eq!(bound_panes.len(), 15);
    // Verify `-m` job control causes tmux `#{pane_current_command}` to report `sleep` rather than `zsh`.
    let fg_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < fg_deadline {
        let _ = backend.poll_events();
        if session_ids
            .iter()
            .all(|&sid| backend.session_foreground_command(sid).as_deref() == Some("sleep"))
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    for &sid in &session_ids {
        assert_eq!(
            backend.session_foreground_command(sid).as_deref(),
            Some("sleep"),
            "expected -m job control to report foreground command `sleep` for {sid:?}"
        );
    }
    // None of our 15 newly spawned panes should have been prematurely announced to discovered_tx.
    let stray_discovered = backend.drain_discovered_panes();
    for pane in &stray_discovered {
        assert!(
            !bound_panes.contains(&pane.pane.pane_id),
            "spawned pane {} was prematurely announced to discovered_tx",
            pane.pane.pane_id
        );
    }

    drop(backend);
    Ok(())
}

struct CLocaleTmuxTransport {
    tmux_bin: String,
    socket_name: String,
}

impl TmuxTransport for CLocaleTmuxTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        let mut child = Command::new(&self.tmux_bin)
            .args([
                "-L",
                &self.socket_name,
                "-f",
                "/dev/null",
                "-u",
                "-C",
                "attach-session",
            ])
            .env("LC_ALL", "C")
            .env_remove("LANG")
            .env_remove("LC_CTYPE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| CoreError::backend("spawn local tmux -u -C", err.to_string()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::backend("local tmux stdin", "missing piped stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::backend("local tmux stdout", "missing piped stdout"))?;

        Ok(TmuxTransportConnection {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            shutdown: Box::new(move || {
                let _ = child.kill();
                let _ = child.wait();
            }),
        })
    }
}

#[test]
fn real_tmux_integration_utf8_flag_preserves_tabs_under_c_locale() -> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        return Ok(());
    };
    let Ok(home_raw) = std::env::var("HOME") else {
        return Ok(());
    };

    let socket_name = format!("cb-int-utf8-c-locale-{}", std::process::id());
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let _cleanup_guard = TempTmuxServer {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };

    let create_status = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "utf8-base",
            "-c",
            &home_raw,
            "/bin/sh",
        ])
        .env("LC_ALL", "C")
        .env_remove("LANG")
        .env_remove("LC_CTYPE")
        .status()
        .map_err(|err| CoreError::backend("pre-create utf8 tmux session", err.to_string()))?;
    assert!(create_status.success());

    let mut host_config = make_test_host_config()?;
    host_config.adopt_existing_sessions = true;
    let transport = CLocaleTmuxTransport {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
    };
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        host_config.clone(),
        transport,
        Duration::from_millis(50),
        Duration::from_millis(200),
    )?;

    // Wait for initial handshake & bootstrap `list-panes` discovery under LC_ALL=C.
    let handshake_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < handshake_deadline {
        if backend.connection_status() == RemoteConnectionStatus::Connected
            && backend.has_completed_initial_sync()
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(backend.connection_status(), RemoteConnectionStatus::Connected);

    let discovered = backend.drain_discovered_panes();
    assert!(
        !discovered.is_empty(),
        "expected initial list-panes rows to retain tabs and parse cleanly under LC_ALL=C"
    );
    assert!(
        discovered
            .iter()
            .any(|pane| pane.pane.session_name == "utf8-base" && pane.pane.pane_id.starts_with('%')),
        "expected discovered pane in session `utf8-base`, got: {discovered:?}"
    );

    // Also verify `new-window -P -F` parses cleanly under LC_ALL=C.
    let sid = SessionId::new(901);
    backend.spawn_session(owo_mux_core::SessionSpawnConfig {
        session_id: sid,
        host_id: host_config.id.clone(),
        title: Some("utf8-spawn".into()),
        working_directory: Some(home_raw),
        program: Some("/bin/sh".into()),
        args: vec![],
        initial_size: TerminalSize::new(80, 24, 8, 16)?,
        extra_env: Default::default(),
    })?;

    let bind_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < bind_deadline {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id,
                message,
            } = event
            {
                return Err(CoreError::backend(
                    "utf8-c-locale",
                    format!("session {session_id:?} failed under LC_ALL=C: {message}"),
                ));
            }
        }
        if backend.session_tmux_pane_id(sid).is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let bound_pane_id = backend.session_tmux_pane_id(sid).ok_or_else(|| {
        CoreError::backend(
            "utf8-c-locale",
            "new-window pane did not bind under LC_ALL=C",
        )
    })?;
    assert!(
        bound_pane_id.starts_with('%'),
        "expected valid tmux pane id, got `{bound_pane_id}`"
    );

    drop(backend);
    Ok(())
}

#[test]
fn send_keys_tmux_error_emits_session_output_error_instead_of_ignoring() -> Result<(), CoreError> {
    let (transport, _connect_count) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let config = RemoteHostConfig::new(HostId::new("mini"), "Mac mini", "mini")
        .map_err(CoreError::from)?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        config,
        transport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let _pause = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    let _list = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tzsh\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 100 3 1\n",
    ));

    let mut discovered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);

    let session_id = SessionId::new(6161);
    backend.adopt_pane(session_id, &discovered[0], TerminalSize::new(80, 24, 8, 16)?)?;
    let _resize = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    ack_pane_modes_query(&conn, "%0")?;
    let _capture = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 5 1\n%end 101 5 1\n");

    backend.write_input(session_id, b"/tmp/drop.png")?;
    let cmd_keys = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        cmd_keys.starts_with("send-keys -t %0 -H "),
        "expected send-keys -H, got {cmd_keys:?}"
    );
    conn.send_wire("%begin 102 6 1\ncan't find pane: %0\n%error 102 6 1\n");

    let mut observed_error = None;
    let err_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < err_deadline && observed_error.is_none() {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id: err_sid,
                message,
            } = event
                && err_sid == session_id
            {
                observed_error = Some(message);
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }

    let message = observed_error.ok_or_else(|| {
        CoreError::backend(
            "test",
            "expected SessionOutputEvent::Error on send-keys %error",
        )
    })?;
    assert!(
        message.contains("send-keys") && message.contains("can't find pane: %0"),
        "expected send-keys error detail, got {message:?}"
    );
    Ok(())
}

#[test]
fn write_input_while_disconnected_queues_fifo_flushes_on_live_reconcile_and_errors_on_overflow()
-> Result<(), CoreError> {
    let (transport, _connect_count) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;
    let config = RemoteHostConfig::new(HostId::new("mini"), "Mac mini", "mini")
        .map_err(CoreError::from)?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        config,
        transport,
        Duration::from_millis(40),
        Duration::from_secs(30),
    )?;

    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let _pause = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    let _list = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tzsh\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 100 3 1\n",
    ));

    let mut discovered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(discovered.len(), 1);

    let session_id = SessionId::new(6162);
    backend.adopt_pane(session_id, &discovered[0], TerminalSize::new(80, 24, 8, 16)?)?;
    let _resize = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    ack_pane_modes_query(&conn1, "%0")?;
    let _capture = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 5 1\n%end 101 5 1\n");

    conn1.send_wire("%exit\n");
    drop(conn1);
    let disc_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < disc_deadline
        && backend.connection_status() == RemoteConnectionStatus::Connected
    {
        thread::sleep(Duration::from_millis(5));
    }
    assert_ne!(backend.connection_status(), RemoteConnectionStatus::Connected);

    backend.write_input(session_id, b"ab")?;
    backend.write_input(session_id, b"cd\r")?;
    assert_eq!(
        backend.echo_latency(session_id),
        None,
        "queued reconnect input must not stamp echo_latency before Connected"
    );

    backend.write_input(session_id, &vec![b'z'; 64 * 1024])?;
    let mut observed_overflow = None;
    let err_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < err_deadline && observed_overflow.is_none() {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id: err_sid,
                message,
            } = event
                && err_sid == session_id
            {
                observed_overflow = Some(message);
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let overflow_msg = observed_overflow.ok_or_else(|| {
        CoreError::backend(
            "test",
            "expected SessionOutputEvent::Error when reconnect input queue overflows 64 KiB",
        )
    })?;
    assert!(
        overflow_msg.contains("mini") && overflow_msg.contains("65536"),
        "expected host id and 64 KiB limit in overflow error, got {overflow_msg:?}"
    );

    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    let _recon_pause = conn2.recv_command(Duration::from_secs(2))?;
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");
    let _recon_list = conn2.recv_command(Duration::from_secs(2))?;
    let _recon_resize = conn2.recv_command(Duration::from_secs(2))?;
    let _recon_modes = conn2.recv_command(Duration::from_secs(2))?;
    let _recon_capture = conn2.recv_command(Duration::from_secs(2))?;
    conn2.send_wire(concat!(
        "%begin 200 3 1\n",
        "$0\texisting\t@0\tzsh\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 200 3 1\n",
    ));
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");
    conn2.send_wire("%begin 200 5 1\n%end 200 5 1\n");
    conn2.send_wire("%begin 200 6 1\n%end 200 6 1\n");

    let first_keys = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(first_keys, "send-keys -t %0 -H 61 62\n");
    let second_keys = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(second_keys, "send-keys -t %0 -H 63 64 0d\n");
    Ok(())
}

#[test]
fn write_input_queued_during_reconnect_errors_and_discards_when_pane_died() -> Result<(), CoreError>
{
    let (transport, _) = ScriptedTransport::new();
    let conn1 = transport.push_connection()?;
    let conn2 = transport.push_connection()?;
    let config = RemoteHostConfig::new(HostId::new("mini"), "Mac mini", "mini")
        .map_err(CoreError::from)?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        config,
        transport,
        Duration::from_millis(40),
        Duration::from_secs(30),
    )?;

    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let _ = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    let _ = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tzsh\t%0\t/workspace\t0\t\t\t4242\tzsh\n",
        "%end 100 3 1\n",
    ));
    let mut discovered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        thread::sleep(Duration::from_millis(10));
    }
    let session_id = SessionId::new(6163);
    backend.adopt_pane(session_id, &discovered[0], TerminalSize::new(80, 24, 8, 16)?)?;
    let _ = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    ack_pane_modes_query(&conn1, "%0")?;
    let _ = conn1.recv_command(Duration::from_secs(2))?;
    conn1.send_wire("%begin 101 5 1\n%end 101 5 1\n");

    conn1.send_wire("%exit\n");
    drop(conn1);
    let disc_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < disc_deadline
        && backend.connection_status() == RemoteConnectionStatus::Connected
    {
        thread::sleep(Duration::from_millis(5));
    }
    backend.write_input(session_id, b"lost\r")?;

    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    let _ = conn2.recv_command(Duration::from_secs(2))?;
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");
    let _ = conn2.recv_command(Duration::from_secs(2))?;
    let _ = conn2.recv_command(Duration::from_secs(2))?;
    let _ = conn2.recv_command(Duration::from_secs(2))?;
    let _ = conn2.recv_command(Duration::from_secs(2))?;
    conn2.send_wire(concat!(
        "%begin 200 3 1\n",
        "$0\texisting\t@0\tzsh\t%0\t/workspace\t1\t1\t\t4242\tzsh\n",
        "%end 200 3 1\n",
    ));
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");
    conn2.send_wire("%begin 200 5 1\n%end 200 5 1\n");
    conn2.send_wire("%begin 200 6 1\n%end 200 6 1\n");

    let mut observed_error = None;
    let err_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < err_deadline && observed_error.is_none() {
        for event in backend.poll_events() {
            if let SessionOutputEvent::Error {
                session_id: err_sid,
                message,
            } = event
                && err_sid == session_id
            {
                observed_error = Some(message);
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let message = observed_error.ok_or_else(|| {
        CoreError::backend(
            "test",
            "expected SessionOutputEvent::Error when queued reconnect input targets a dead pane",
        )
    })?;
    assert!(
        message.contains("%0") && message.contains("mini"),
        "expected pane id and host id in dead-pane discard error, got {message:?}"
    );
    assert!(
        conn2.recv_command(Duration::from_millis(100)).is_err(),
        "dead pane must never receive flushed send-keys"
    );
    Ok(())
}

#[test]
fn write_terminal_reply_forwards_only_osc7501_and_suppresses_standard_vt_replies()
-> Result<(), CoreError> {
    let (transport, _) = ScriptedTransport::new();
    let conn = transport.push_connection()?;
    let config = make_test_host_config()?;
    let mut backend = RemoteTmuxSessionBackend::with_transport(
        config,
        transport,
        Duration::from_millis(25),
        Duration::from_secs(30),
    )?;

    conn.send_wire("%begin 100 1 0\n%end 100 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 100 2 1\n%end 100 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tclaude\t%0\t/workspace\t0\t\t\t4242\tclaude\n",
        "%end 100 3 1\n",
    ));
    let mut discovered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && discovered.is_empty() {
        discovered = backend.drain_discovered_panes();
        thread::sleep(Duration::from_millis(10));
    }
    let session_id = SessionId::new(6240);
    backend.adopt_pane(session_id, &discovered[0], TerminalSize::new(80, 24, 8, 16)?)?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 4 1\n%end 101 4 1\n");
    ack_pane_modes_query(&conn, "%0")?;
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 101 5 1\n%end 101 5 1\n");

    backend.write_terminal_reply(session_id, b"\x1b[?62;22c")?;
    backend.write_terminal_reply(session_id, b"\x1b[1;1R")?;
    backend.write_terminal_reply(session_id, b"\x1b]11;rgb:0000/0000/0000\x1b\\")?;
    assert!(
        conn.recv_command(Duration::from_millis(100)).is_err(),
        "standard VT replies must be suppressed on RemoteTmuxSessionBackend"
    );

    backend.write_terminal_reply(session_id, OSC_7501_CAPABILITY_RESPONSE)?;
    let cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(
        cmd.starts_with("send-keys -t %0 -H "),
        "OSC 7501 capability response must forward over send-keys -H, got {cmd:?}"
    );
    Ok(())
}
