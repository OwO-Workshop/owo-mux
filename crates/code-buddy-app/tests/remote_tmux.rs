use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use code_buddy_app::{
    GhosttyTerminalBackend, LocalPtySessionBackend, MultiHostSessionBackend,
    RemoteConnectionStatus, RemoteTmuxSessionBackend, TmuxTransport, TmuxTransportConnection,
};
use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, RemoteHostConfig, SILENCE_DEBOUNCE_MS, SessionBackend,
    SessionId, SessionOutputEvent, SessionStatus, TerminalSize,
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

fn make_test_host_config() -> Result<RemoteHostConfig, CoreError> {
    RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini").map_err(CoreError::from)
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
        "$0\texisting\t@0\tclaude\t%0\t/Volumes/Tabletop\t0\t\t\t4242\tclaude\n",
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

    let cmd_capture = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn1.send_wire("%begin 101 5 1\nprior history line\n%end 101 5 1\n");

    conn1.send_wire("%extended-output %0 0 : \\033]7501;needs_attention\\007prompt\n");
    conn1.send_wire("%pause %0\n");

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
        "$0\texisting\t@0\tclaude\t%0\t/Volumes/Tabletop\t0\t\t\t4242\tclaude\n",
        "%end 200 3 1\n",
    ));

    let recon_resize = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_resize, "refresh-client -C @0:100x30\n");
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");

    let recon_capture = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn2.send_wire("%begin 200 5 1\nresynced after reconnect\n%end 200 5 1\n");

    conn2.send_wire("%window-renamed @0 claude[dead]\n");
    let dead_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(dead_list.starts_with("list-panes -s -F "));
    conn2.send_wire(concat!(
        "%begin 201 6 1\n",
        "$0\texisting\t@0\tclaude[dead]\t%0\t/Volumes/Tabletop\t1\t42\t\t4242\tclaude\n",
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

    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 10 3 1\n",
        "$0\twork\t@0\tzsh\t%0\t/Volumes/Tabletop\t0\t\t\t101\tzsh\n",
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
        &HostId::new("mbp"),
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

    // Pre-create a session whose name DIFFERS from default `code-buddy` BEFORE Code Buddy connects.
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

    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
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

    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let mut multi =
        MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    multi.add_remote_host(host_config.id.clone(), remote_backend);

    conn.send_wire("%begin 10 1 0\n%end 10 1 0\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire("%begin 10 2 1\n%end 10 2 1\n");
    let _ = conn.recv_command(Duration::from_secs(2))?;
    conn.send_wire(concat!(
        "%begin 10 3 1\n",
        "$0\twork\t@0\tzsh\t%0\t/Volumes/Tabletop\t0\t\t\t101\tzsh\n",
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

    runtime.pump_events_at(100)?;
    assert_eq!(
        runtime
            .controller()
            .session(remote_session_id)
            .and_then(|s| s.working_directory.as_deref()),
        Some("/Volumes/Tabletop")
    );

    conn.send_wire("%window-renamed @0 code-buddy\n");
    let list_cmd = conn.recv_command(Duration::from_secs(2))?;
    assert!(list_cmd.starts_with("list-panes -s -F "));
    conn.send_wire(concat!(
        "%begin 12 6 1\n",
        "$0\twork\t@0\tcode-buddy\t%0\t/Volumes/Tabletop/Office/code-buddy\t0\t\t\t101\tzsh\n",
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
            == Some("/Volumes/Tabletop/Office/code-buddy")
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
        Some("/Volumes/Tabletop/Office/code-buddy")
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

    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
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
            "$0\tcode-buddy\t@2\tagy-mini\t%5\t/Users/constdecimalserrno/Office\t0\t\t\t999\tzsh\n",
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
        "agy-mini".into(),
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
        sent_cmd.contains(" -n 'agy-mini'"),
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
    let local_host = Host::local(HostId::new("mini"), "Mac Mini");
    let multi = MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime =
        CockpitRuntime::new(local_host, multi, initial_size, GhosttyTerminalBackend::new);

    let session_id = runtime.spawn_session(
        &HostId::new("mini"),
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
        Some(SessionStatus::NeedsAttention),
        "expected unfocused `-lic \"...; exec zsh\"` session to transition to NeedsAttention after command exit"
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

    let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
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
        "$0\tcode-buddy\t@0\twork\t%3\t/Volumes/Tabletop\t0\t\t\t4242\tzsh\n",
        "%end 100 3 1\n",
    ));

    let local_host_id = HostId::new("mbp");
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
                "$0\tcode-buddy\t@1\tnew-win\t%9\t/Volumes/Tabletop\t0\t\t\t5151\tzsh\n",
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

    multi.spawn_session(code_buddy_core::SessionSpawnConfig {
        session_id: spawned_id,
        host_id: host_config.id.clone(),
        title: Some("spawned".into()),
        program: None,
        args: Vec::new(),
        working_directory: None,
        initial_size: size,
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

    let local_host_id = HostId::new("mbp");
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
