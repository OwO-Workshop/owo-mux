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
    CockpitRuntime, CoreError, Host, HostId, RemoteHostConfig, SessionBackend, SessionId,
    SessionOutputEvent, SessionStatus, TerminalSize,
};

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

struct FakeConnectionHandle {
    server_out_tx: Sender<Vec<u8>>,
    client_in_rx: Receiver<String>,
}

impl FakeConnectionHandle {
    fn send_wire(&self, wire: &str) {
        let _ = self.server_out_tx.send(wire.as_bytes().to_vec());
    }

    fn recv_command(&self, timeout: Duration) -> Result<String, CoreError> {
        self.client_in_rx
            .recv_timeout(timeout)
            .map_err(|err| CoreError::backend("fake tmux recv_command", err.to_string()))
    }
}

struct ScriptedTransport {
    connections: Arc<Mutex<VecDeque<TmuxTransportConnection>>>,
    connect_count: Arc<Mutex<usize>>,
}

impl ScriptedTransport {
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

    // Connection 1 startup: startup flags=0 block, then pause-after and list-panes.
    conn1.send_wire("%begin 100 1 0\n%end 100 1 0\n");

    let cmd1 = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd1, "refresh-client -f pause-after=5\n");
    conn1.send_wire("%begin 100 2 1\n%end 100 2 1\n");

    let cmd2 = conn1.recv_command(Duration::from_secs(2))?;
    assert!(cmd2.starts_with("list-panes -a -F "));
    conn1.send_wire(concat!(
        "%begin 100 3 1\n",
        "$0\texisting\t@0\tclaude\t%0\t/Volumes/Tabletop\t0\t\t4242\tclaude\n",
        "%end 100 3 1\n",
    ));

    // Wait for pre-existing pane discovery.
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

    // Adopt the discovered pane and expect resize + capture-pane replay.
    let session_id = SessionId::new(1);
    let size = TerminalSize::new(100, 30, 8, 16)?;
    backend.adopt_pane(session_id, &discovered[0], size)?;

    let cmd_resize = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_resize, "refresh-client -C @0:100x30\n");
    conn1.send_wire("%begin 101 4 1\n%end 101 4 1\n");

    let cmd_capture = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn1.send_wire("%begin 101 5 1\nprior history line\n%end 101 5 1\n");

    // Stream %extended-output containing raw OSC 7501 + trigger %pause flow control.
    conn1.send_wire("%extended-output %0 0 : \\033]7501;needs_attention\\007prompt\n");
    conn1.send_wire("%pause %0\n");

    let cmd_pause_capture = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_pause_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn1.send_wire("%begin 102 6 1\nsnapshot after pause\n%end 102 6 1\n");

    let cmd_continue = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_continue, "refresh-client -A '%0:continue'\n");
    conn1.send_wire("%begin 102 7 1\n%end 102 7 1\n%continue %0\n");

    // Write user bytes and verify send-keys -H encoding.
    backend.write_input(session_id, b"hi\r")?;
    let cmd_keys = conn1.recv_command(Duration::from_secs(2))?;
    assert_eq!(cmd_keys, "send-keys -t %0 -H 68 69 0d\n");
    conn1.send_wire("%begin 103 8 1\n%end 103 8 1\n");

    // Simulate abrupt socket drop (%exit + EOF on conn1) -> automatic reconnect on conn2!
    conn1.send_wire("%exit\n");
    drop(conn1);

    conn2.send_wire("%begin 200 1 0\n%end 200 1 0\n");
    let recon_pause = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_pause, "refresh-client -f pause-after=5\n");
    conn2.send_wire("%begin 200 2 1\n%end 200 2 1\n");

    let recon_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(recon_list.starts_with("list-panes -a -F "));
    conn2.send_wire(concat!(
        "%begin 200 3 1\n",
        "$0\texisting\t@0\tclaude\t%0\t/Volumes/Tabletop\t0\t\t4242\tclaude\n",
        "%end 200 3 1\n",
    ));

    let recon_resize = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_resize, "refresh-client -C @0:100x30\n");
    conn2.send_wire("%begin 200 4 1\n%end 200 4 1\n");

    let recon_capture = conn2.recv_command(Duration::from_secs(2))?;
    assert_eq!(recon_capture, "capture-pane -t %0 -p -e -J -S -\n");
    conn2.send_wire("%begin 200 5 1\nresynced after reconnect\n%end 200 5 1\n");

    // Trigger pane_dead=1 with exit status 42 via %window-renamed -> list-panes refresh.
    conn2.send_wire("%window-renamed @0 claude[dead]\n");
    let dead_list = conn2.recv_command(Duration::from_secs(2))?;
    assert!(dead_list.starts_with("list-panes -a -F "));
    conn2.send_wire(concat!(
        "%begin 201 6 1\n",
        "$0\texisting\t@0\tclaude[dead]\t%0\t/Volumes/Tabletop\t1\t42\t4242\tclaude\n",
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
    assert!(combined.contains("snapshot after pause"));
    assert!(combined.contains("resynced after reconnect"));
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

struct LocalTmuxSocketTransport {
    tmux_bin: String,
    socket_name: String,
    session_name: String,
}

impl TmuxTransport for LocalTmuxSocketTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        let mut child = Command::new(&self.tmux_bin)
            .args([
                "-L",
                &self.socket_name,
                "-f",
                "/dev/null",
                "-C",
                "new-session",
                "-A",
                "-s",
                &self.session_name,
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
fn real_tmux_integration_adopts_spawns_forwards_osc7501_reports_pane_dead_and_detaches_on_drop()
-> Result<(), CoreError> {
    let Some(tmux_bin) = find_tmux_binary() else {
        // Real tmux is installed on mini; skip only if run on a host without tmux.
        return Ok(());
    };

    let socket_name = format!("cb-int-{}", std::process::id());
    let session_name = "adopted-work".to_string();

    // Ensure clean slate for this isolated test socket.
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // Pre-create an existing tmux session BEFORE Code Buddy connects (tests real adoption!).
    let create_status = Command::new(&tmux_bin)
        .args([
            "-L",
            &socket_name,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            &session_name,
            "/bin/sh",
        ])
        .status()
        .map_err(|err| CoreError::backend("pre-create tmux session", err.to_string()))?;
    assert!(create_status.success());

    let host_config = RemoteHostConfig {
        tmux_socket: Some(socket_name.clone()),
        tmux_session: session_name.clone(),
        ..make_test_host_config()?
    };
    let transport = LocalTmuxSocketTransport {
        tmux_bin: tmux_bin.clone(),
        socket_name: socket_name.clone(),
        session_name: session_name.clone(),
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

    // 1. Discover and adopt the pre-existing remote tmux pane automatically.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut adopted_id = None;
    while Instant::now() < deadline {
        let discovered = runtime.session_backend_mut().drain_discovered_panes();
        if let Some(pane) = discovered.into_iter().next() {
            let sid = runtime.adopt_session(
                &pane.host_id,
                pane.display_title(),
                pane.pane.working_directory.clone(),
            )?;
            let viewport_size = runtime.viewport_size();
            runtime
                .session_backend_mut()
                .adopt_remote_pane(sid, &pane, viewport_size)?;
            adopted_id = Some(sid);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        adopted_id.is_some(),
        "expected pre-existing tmux session to be discovered and adopted"
    );

    // 2. Spawn a brand-new remote Session on `mini`, write OSC 7501 + marker, and exit with code 7.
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

    // Also verify a local PTY Session runs side-by-side in the same MultiHostSessionBackend.
    let local_id = runtime.spawn_session(
        &HostId::new("mbp"),
        "local-check".into(),
        Some("/bin/sh".into()),
        Vec::new(),
        Some("/tmp".into()),
    )?;
    assert_eq!(runtime.controller().sessions().len(), 3);
    runtime.close_session(local_id)?;

    // 3. Dropping runtime must detach cleanly WITHOUT killing the pre-existing tmux session!
    drop(runtime);
    let still_alive = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "has-session", "-t", &session_name])
        .status()
        .map_err(|err| CoreError::backend("check tmux has-session", err.to_string()))?;
    assert!(
        still_alive.success(),
        "expected remote tmux session to survive local backend drop"
    );

    // Clean up isolated test server.
    let _ = Command::new(&tmux_bin)
        .args(["-L", &socket_name, "kill-server"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}
