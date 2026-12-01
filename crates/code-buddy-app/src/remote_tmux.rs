use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use code_buddy_core::{
    CoreError, HostId, RemoteHostConfig, SessionBackend, SessionId, SessionOutputEvent,
    SessionSpawnConfig, TerminalSize, TmuxCommandBlock, TmuxControlEvent, TmuxControlParser,
    TmuxFlowController, TmuxPaneInfo, build_remote_tmux_command, build_ssh_control_args,
    default_control_socket_path, encode_capture_pane, encode_detach_client, encode_kill_pane,
    encode_list_panes, encode_new_window, encode_refresh_client_pause_after,
    encode_refresh_client_size, encode_send_keys_hex, encode_set_remain_on_exit, parse_pane_list,
    unwrap_tmux_passthrough_sequences,
};

use crate::local_pty::LocalPtySessionBackend;

/// Read buffer size (8 KiB) for streaming `tmux -C` stdout over SSH.
const TMUX_READ_BUFFER_BYTES: usize = 8192;
/// Bounded output event queue applying backpressure from remote `tmux` panes to GPUI ticks.
const MAX_QUEUED_REMOTE_EVENTS: usize = 512;
/// Bounded queue of newly discovered pre-existing remote `tmux` panes awaiting adoption.
const MAX_QUEUED_DISCOVERED_PANES: usize = 128;
/// Maximum remote events drained per UI poll tick so bursts never starve local input.
const MAX_REMOTE_EVENTS_PER_POLL: usize = 128;
/// Initial reconnect backoff after an unexpected socket drop or laptop wake.
const DEFAULT_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// Upper bound on exponential reconnect backoff so recovery stays fast after lid-open wake.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
/// Interval for refreshing `list-panes` to detect new remote sessions and `pane_dead_status`.
const DEFAULT_PANE_LIVENESS_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum wait time for a synchronous `new-window` response before failing cleanly.
const SPAWN_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Slice sleep used while backing off so `Drop` wakes and joins cleanly without blocking.
const BACKOFF_SLEEP_SLICE: Duration = Duration::from_millis(25);

/// Live connection status for a remote SSH Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteConnectionStatus {
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
        last_error: Option<String>,
    },
    Disconnected,
}

/// Pre-existing remote `tmux` pane discovered on a remote Host, ready to adopt into the Sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRemotePane {
    pub host_id: HostId,
    pub pane: TmuxPaneInfo,
}

impl DiscoveredRemotePane {
    /// Returns a readable Sidebar Session title for an adopted remote pane.
    pub fn display_title(&self) -> String {
        let win = self.pane.window_name.trim();
        let sess = self.pane.session_name.trim();
        if !win.is_empty() && !sess.is_empty() && win != sess {
            format!("{sess}:{win}")
        } else if !win.is_empty() {
            win.to_string()
        } else if !sess.is_empty() {
            sess.to_string()
        } else {
            format!("tmux {}", self.pane.pane_id)
        }
    }
}

/// Active bidirectional byte stream returned by a `TmuxTransport` implementation.
pub struct TmuxTransportConnection {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    pub shutdown: Box<dyn FnOnce() + Send>,
}

/// Transport seam connecting `RemoteTmuxSessionBackend` to `tmux` Control Mode (`PROG-043`).
pub trait TmuxTransport: Send + 'static {
    /// Opens a fresh `tmux -C` control-mode stream (over OpenSSH `ControlPersist` in production).
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError>;
}

/// Real OpenSSH `ControlMaster`/`ControlPersist` transport (`ssh -T`, `Compression=no` on LAN).
pub struct SshTmuxTransport {
    host: RemoteHostConfig,
}

impl SshTmuxTransport {
    /// Creates an OpenSSH control-mode transport for `host`.
    pub fn new(host: RemoteHostConfig) -> Self {
        Self { host }
    }
}

impl TmuxTransport for SshTmuxTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        let remote_command = build_remote_tmux_command(&self.host).map_err(CoreError::from)?;
        let socket_path = default_control_socket_path(&self.host.id);
        let socket_str = socket_path.to_string_lossy().into_owned();
        let ssh_args = build_ssh_control_args(&self.host, &socket_str, &remote_command)
            .map_err(CoreError::from)?;

        let mut child = Command::new("ssh")
            .args(&ssh_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                CoreError::backend(
                    format!("spawn ssh control transport for {}", self.host.id),
                    err.to_string(),
                )
            })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            CoreError::backend("ssh transport stdin", "child process missing piped stdin")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            CoreError::backend("ssh transport stdout", "child process missing piped stdout")
        })?;

        Ok(TmuxTransportConnection {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            shutdown: Box::new(move || {
                // Terminating the local `ssh -T` client detaches cleanly; remote `tmux` and
                // the OpenSSH `ControlPersist` master socket stay alive independently.
                let _ = child.kill();
                let _ = child.wait();
            }),
        })
    }
}

enum WorkerCommand {
    SpawnSession {
        config: SessionSpawnConfig,
        title: Option<String>,
        reply_tx: Sender<Result<(), CoreError>>,
    },
    AdoptPane {
        session_id: SessionId,
        pane: TmuxPaneInfo,
        size: TerminalSize,
        reply_tx: Sender<Result<(), CoreError>>,
    },
    WriteInput {
        session_id: SessionId,
        bytes: Vec<u8>,
        reply_tx: Sender<Result<(), CoreError>>,
    },
    ResizeSession {
        session_id: SessionId,
        size: TerminalSize,
        reply_tx: Sender<Result<(), CoreError>>,
    },
    CloseSession {
        session_id: SessionId,
        reply_tx: Sender<Result<(), CoreError>>,
    },
    Shutdown,
}

enum WorkerInput {
    Command(WorkerCommand),
    Wire {
        generation: u64,
        event: TmuxControlEvent,
    },
    Disconnected {
        generation: u64,
        reason: String,
    },
}

enum PendingCommand {
    Ignore,
    ListPanes,
    CapturePane {
        session_id: SessionId,
    },
    SpawnWindow {
        session_id: SessionId,
        size: TerminalSize,
        reply_tx: Sender<Result<(), CoreError>>,
    },
}

#[derive(Debug, Clone)]
struct BoundPane {
    pane_id: String,
    window_id: String,
    size: TerminalSize,
    exited: bool,
}

struct ActiveConnection {
    generation: u64,
    stdin: Box<dyn Write + Send>,
    shutdown: Option<Box<dyn FnOnce() + Send>>,
    pending_commands: VecDeque<PendingCommand>,
}

impl ActiveConnection {
    fn write_command(&mut self, command: &str, pending: PendingCommand) -> Result<(), CoreError> {
        self.stdin
            .write_all(command.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|err| CoreError::backend("write tmux control stdin", err.to_string()))?;
        self.pending_commands.push_back(pending);
        Ok(())
    }

    fn close(mut self) {
        drop(self.stdin);
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

/// Remote SSH `SessionBackend` driving `tmux` Control Mode (`tmux -C`) over OpenSSH `ControlPersist`.
///
/// Adopts pre-existing remote `tmux` sessions, forwards raw OSC 7501 and `pane_dead_status`,
/// recovers automatically from dropped sockets / laptop sleep, and detaches cleanly on `Drop`.
pub struct RemoteTmuxSessionBackend {
    host_config: RemoteHostConfig,
    worker_tx: Sender<WorkerInput>,
    event_rx: Receiver<SessionOutputEvent>,
    discovered_rx: Receiver<DiscoveredRemotePane>,
    status: Arc<Mutex<RemoteConnectionStatus>>,
    shutdown_flag: Arc<AtomicBool>,
    worker_handle: Option<JoinHandle<()>>,
}

impl RemoteTmuxSessionBackend {
    /// Creates a remote `tmux` backend connected over OpenSSH `ControlMaster`/`ControlPersist`.
    pub fn new(host_config: RemoteHostConfig) -> Result<Self, CoreError> {
        host_config.validate().map_err(CoreError::from)?;
        let transport = SshTmuxTransport::new(host_config.clone());
        Self::with_transport(
            host_config,
            transport,
            DEFAULT_RECONNECT_INITIAL_BACKOFF,
            DEFAULT_PANE_LIVENESS_POLL_INTERVAL,
        )
    }

    /// Creates a remote `tmux` backend with an injected `TmuxTransport` seam (`PROG-039`, `PROG-043`).
    pub fn with_transport<T: TmuxTransport>(
        host_config: RemoteHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
    ) -> Result<Self, CoreError> {
        host_config.validate().map_err(CoreError::from)?;

        let (worker_tx, worker_rx) = mpsc::channel::<WorkerInput>();
        let (event_tx, event_rx) =
            mpsc::sync_channel::<SessionOutputEvent>(MAX_QUEUED_REMOTE_EVENTS);
        let (discovered_tx, discovered_rx) =
            mpsc::sync_channel::<DiscoveredRemotePane>(MAX_QUEUED_DISCOVERED_PANES);
        let status = Arc::new(Mutex::new(RemoteConnectionStatus::Connecting));
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let worker_state = RemoteWorker {
            host_config: host_config.clone(),
            transport,
            worker_tx: worker_tx.clone(),
            worker_rx,
            event_tx,
            discovered_tx,
            status: Arc::clone(&status),
            shutdown_flag: Arc::clone(&shutdown_flag),
            initial_reconnect_backoff,
            liveness_poll_interval,
            generation: 0,
            connection: None,
            flow: TmuxFlowController::new(host_config.pause_after_secs),
            sessions_by_id: HashMap::new(),
            session_by_pane: HashMap::new(),
            announced_panes: HashSet::new(),
            closed_panes: HashSet::new(),
            last_liveness_poll: Instant::now(),
        };

        let thread_name = format!("code-buddy-tmux-{}", host_config.id);
        let worker_handle = thread::Builder::new()
            .name(thread_name)
            .spawn(move || worker_state.run())
            .map_err(|err| CoreError::backend("spawn remote tmux worker", err.to_string()))?;

        Ok(Self {
            host_config,
            worker_tx,
            event_rx,
            discovered_rx,
            status,
            shutdown_flag,
            worker_handle: Some(worker_handle),
        })
    }

    /// Returns this remote Host's configuration.
    pub fn host_config(&self) -> &RemoteHostConfig {
        &self.host_config
    }

    /// Returns the current connection / reconnect status of the remote SSH transport.
    pub fn connection_status(&self) -> RemoteConnectionStatus {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(RemoteConnectionStatus::Disconnected)
    }

    /// Drains newly discovered pre-existing remote `tmux` panes awaiting adoption.
    pub fn drain_discovered_panes(&mut self) -> Vec<DiscoveredRemotePane> {
        let mut panes = Vec::new();
        while let Ok(pane) = self.discovered_rx.try_recv() {
            panes.push(pane);
        }
        panes
    }

    /// Binds a local `SessionId` to a discovered remote `tmux` pane and triggers resize + scrollback replay.
    pub fn adopt_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.worker_tx
            .send(WorkerInput::Command(WorkerCommand::AdoptPane {
                session_id,
                pane: discovered.pane.clone(),
                size,
                reply_tx,
            }))
            .map_err(|_| CoreError::backend("adopt remote pane", "remote tmux worker stopped"))?;
        reply_rx
            .recv_timeout(SPAWN_RESPONSE_TIMEOUT)
            .map_err(|err| CoreError::backend("adopt remote pane", err.to_string()))?
    }
}

impl SessionBackend for RemoteTmuxSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.worker_tx
            .send(WorkerInput::Command(WorkerCommand::SpawnSession {
                config,
                title: None,
                reply_tx,
            }))
            .map_err(|_| {
                CoreError::backend("spawn remote tmux session", "remote tmux worker stopped")
            })?;
        reply_rx
            .recv_timeout(SPAWN_RESPONSE_TIMEOUT)
            .map_err(|err| CoreError::backend("spawn remote tmux session", err.to_string()))?
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.worker_tx
            .send(WorkerInput::Command(WorkerCommand::WriteInput {
                session_id,
                bytes: bytes.to_vec(),
                reply_tx,
            }))
            .map_err(|_| CoreError::backend("write remote tmux input", "worker stopped"))?;
        reply_rx
            .recv_timeout(SPAWN_RESPONSE_TIMEOUT)
            .map_err(|err| CoreError::backend("write remote tmux input", err.to_string()))?
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.worker_tx
            .send(WorkerInput::Command(WorkerCommand::ResizeSession {
                session_id,
                size,
                reply_tx,
            }))
            .map_err(|_| CoreError::backend("resize remote tmux session", "worker stopped"))?;
        reply_rx
            .recv_timeout(SPAWN_RESPONSE_TIMEOUT)
            .map_err(|err| CoreError::backend("resize remote tmux session", err.to_string()))?
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.worker_tx
            .send(WorkerInput::Command(WorkerCommand::CloseSession {
                session_id,
                reply_tx,
            }))
            .map_err(|_| CoreError::backend("close remote tmux session", "worker stopped"))?;
        reply_rx
            .recv_timeout(SPAWN_RESPONSE_TIMEOUT)
            .map_err(|err| CoreError::backend("close remote tmux session", err.to_string()))?
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        let mut events = Vec::new();
        while events.len() < MAX_REMOTE_EVENTS_PER_POLL {
            match self.event_rx.try_recv() {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        events
    }
}

impl Drop for RemoteTmuxSessionBackend {
    fn drop(&mut self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        let _ = self
            .worker_tx
            .send(WorkerInput::Command(WorkerCommand::Shutdown));
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

struct RemoteWorker<T: TmuxTransport> {
    host_config: RemoteHostConfig,
    transport: T,
    worker_tx: Sender<WorkerInput>,
    worker_rx: Receiver<WorkerInput>,
    event_tx: SyncSender<SessionOutputEvent>,
    discovered_tx: SyncSender<DiscoveredRemotePane>,
    status: Arc<Mutex<RemoteConnectionStatus>>,
    shutdown_flag: Arc<AtomicBool>,
    initial_reconnect_backoff: Duration,
    liveness_poll_interval: Duration,
    generation: u64,
    connection: Option<ActiveConnection>,
    flow: TmuxFlowController,
    sessions_by_id: HashMap<SessionId, BoundPane>,
    session_by_pane: HashMap<String, SessionId>,
    announced_panes: HashSet<String>,
    closed_panes: HashSet<String>,
    last_liveness_poll: Instant,
}

impl<T: TmuxTransport> RemoteWorker<T> {
    fn run(mut self) {
        let mut reconnect_attempt: u32 = 0;
        let mut current_backoff = self.initial_reconnect_backoff;

        while !self.shutdown_flag.load(Ordering::SeqCst) {
            if self.connection.is_none() {
                match self.establish_connection() {
                    Ok(()) => {
                        reconnect_attempt = 0;
                        current_backoff = self.initial_reconnect_backoff;
                    }
                    Err(err) => {
                        reconnect_attempt = reconnect_attempt.saturating_add(1);
                        self.set_status(RemoteConnectionStatus::Reconnecting {
                            attempt: reconnect_attempt,
                            last_error: Some(err.to_string()),
                        });
                        if self.sleep_backoff_or_drain_commands(current_backoff) {
                            break;
                        }
                        current_backoff =
                            current_backoff.saturating_mul(2).min(MAX_RECONNECT_BACKOFF);
                        continue;
                    }
                }
            }

            let timeout = self.time_until_next_liveness_poll();
            match self.worker_rx.recv_timeout(timeout) {
                Ok(WorkerInput::Command(WorkerCommand::Shutdown)) => break,
                Ok(WorkerInput::Command(cmd)) => {
                    self.handle_command(cmd);
                }
                Ok(WorkerInput::Wire { generation, event }) => {
                    if self
                        .connection
                        .as_ref()
                        .is_some_and(|conn| conn.generation == generation)
                    {
                        self.handle_wire_event(event);
                    }
                }
                Ok(WorkerInput::Disconnected { generation, reason }) => {
                    if self
                        .connection
                        .as_ref()
                        .is_some_and(|conn| conn.generation == generation)
                    {
                        self.drop_active_connection(&reason);
                        reconnect_attempt = reconnect_attempt.saturating_add(1);
                        self.set_status(RemoteConnectionStatus::Reconnecting {
                            attempt: reconnect_attempt,
                            last_error: Some(reason),
                        });
                        if self.sleep_backoff_or_drain_commands(current_backoff) {
                            break;
                        }
                        current_backoff =
                            current_backoff.saturating_mul(2).min(MAX_RECONNECT_BACKOFF);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.trigger_liveness_poll();
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        // Detach cleanly on shutdown so remote `tmux` sessions outlive local app restarts.
        if let Some(mut conn) = self.connection.take() {
            let _ = conn.write_command(&encode_detach_client(), PendingCommand::Ignore);
            conn.close();
        }
        self.set_status(RemoteConnectionStatus::Disconnected);
    }

    fn establish_connection(&mut self) -> Result<(), CoreError> {
        let transport_conn = self.transport.connect()?;
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;

        let mut active = ActiveConnection {
            generation,
            stdin: transport_conn.stdin,
            shutdown: Some(transport_conn.shutdown),
            pending_commands: VecDeque::new(),
        };

        // Configure flow control and trigger initial pane discovery immediately on connect.
        let pause_cmd = encode_refresh_client_pause_after(self.host_config.pause_after_secs);
        active.write_command(&pause_cmd, PendingCommand::Ignore)?;
        active.write_command(&encode_list_panes(), PendingCommand::ListPanes)?;

        // Re-apply per-window sizes and replay scrollback for any previously bound Sessions after reconnect.
        let mut bound_sessions: Vec<(SessionId, BoundPane)> = self
            .sessions_by_id
            .iter()
            .filter(|(_, bound)| !bound.exited)
            .map(|(&id, bound)| (id, bound.clone()))
            .collect();
        bound_sessions.sort_by_key(|(id, _)| *id);

        for (session_id, bound) in bound_sessions {
            if let Ok(resize_cmd) = encode_refresh_client_size(Some(&bound.window_id), bound.size) {
                active.write_command(&resize_cmd, PendingCommand::Ignore)?;
            }
            if let Ok(capture_cmd) = encode_capture_pane(&bound.pane_id) {
                active.write_command(&capture_cmd, PendingCommand::CapturePane { session_id })?;
            }
        }

        self.spawn_reader_thread(generation, transport_conn.stdout)?;
        self.flow.clear();
        self.connection = Some(active);
        self.last_liveness_poll = Instant::now();
        self.set_status(RemoteConnectionStatus::Connected);
        Ok(())
    }

    fn spawn_reader_thread(
        &self,
        generation: u64,
        mut stdout: Box<dyn Read + Send>,
    ) -> Result<(), CoreError> {
        let tx = self.worker_tx.clone();
        let thread_name = format!("code-buddy-tmux-read-{}-{generation}", self.host_config.id);
        thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut parser = TmuxControlParser::new();
                let mut buffer = [0_u8; TMUX_READ_BUFFER_BYTES];

                loop {
                    match stdout.read(&mut buffer) {
                        Ok(0) => {
                            if let Ok(events) = parser.finish() {
                                for event in events {
                                    if tx.send(WorkerInput::Wire { generation, event }).is_err() {
                                        return;
                                    }
                                }
                            }
                            let _ = tx.send(WorkerInput::Disconnected {
                                generation,
                                reason: "remote tmux stream reached EOF".into(),
                            });
                            break;
                        }
                        Ok(count) => match parser.feed(&buffer[..count]) {
                            Ok(events) => {
                                for event in events {
                                    if tx.send(WorkerInput::Wire { generation, event }).is_err() {
                                        return;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = tx.send(WorkerInput::Disconnected {
                                    generation,
                                    reason: format!("tmux protocol parse error: {err}"),
                                });
                                break;
                            }
                        },
                        Err(err) => {
                            let _ = tx.send(WorkerInput::Disconnected {
                                generation,
                                reason: format!("remote tmux read error: {err}"),
                            });
                            break;
                        }
                    }
                }
            })
            .map_err(|err| CoreError::backend("spawn tmux reader thread", err.to_string()))?;
        Ok(())
    }

    fn drop_active_connection(&mut self, reason: &str) {
        self.flow.clear();
        if let Some(mut conn) = self.connection.take() {
            while let Some(pending) = conn.pending_commands.pop_front() {
                if let PendingCommand::SpawnWindow { reply_tx, .. } = pending {
                    let _ = reply_tx.send(Err(CoreError::backend(
                        "remote tmux disconnected before spawn completed",
                        reason.to_string(),
                    )));
                }
            }
            conn.close();
        }
    }

    fn sleep_backoff_or_drain_commands(&mut self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice = remaining.min(BACKOFF_SLEEP_SLICE);
            match self.worker_rx.recv_timeout(slice) {
                Ok(WorkerInput::Command(WorkerCommand::Shutdown)) => return true,
                Ok(WorkerInput::Command(cmd)) => self.handle_command(cmd),
                Ok(WorkerInput::Wire { .. } | WorkerInput::Disconnected { .. }) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return true,
            }
        }
        false
    }

    fn handle_command(&mut self, command: WorkerCommand) {
        match command {
            WorkerCommand::SpawnSession {
                config,
                title,
                reply_tx,
            } => {
                if self.sessions_by_id.contains_key(&config.session_id) {
                    let _ = reply_tx.send(Err(CoreError::DuplicateSession(config.session_id)));
                    return;
                }
                let working_dir = config
                    .working_directory
                    .as_deref()
                    .or(self.host_config.default_working_directory.as_deref());
                let cmd_str = match encode_new_window(
                    title.as_deref(),
                    working_dir,
                    config.program.as_deref(),
                    &config.args,
                ) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        let _ = reply_tx.send(Err(CoreError::from(err)));
                        return;
                    }
                };
                let Some(conn) = self.connection.as_mut() else {
                    let _ = reply_tx.send(Err(CoreError::backend(
                        "spawn remote session",
                        format!("remote host {} is not connected", self.host_config.id),
                    )));
                    return;
                };
                if let Err(err) = conn.write_command(
                    &cmd_str,
                    PendingCommand::SpawnWindow {
                        session_id: config.session_id,
                        size: config.initial_size,
                        reply_tx,
                    },
                ) {
                    self.drop_active_connection(&err.to_string());
                }
            }
            WorkerCommand::AdoptPane {
                session_id,
                pane,
                size,
                reply_tx,
            } => {
                if self.sessions_by_id.contains_key(&session_id) {
                    let _ = reply_tx.send(Err(CoreError::DuplicateSession(session_id)));
                    return;
                }
                let pane_id = pane.pane_id.clone();
                let window_id = pane.window_id.clone();
                self.announced_panes.insert(pane_id.clone());
                self.session_by_pane.insert(pane_id.clone(), session_id);
                self.sessions_by_id.insert(
                    session_id,
                    BoundPane {
                        pane_id: pane_id.clone(),
                        window_id: window_id.clone(),
                        size,
                        exited: pane.is_dead,
                    },
                );

                if let Some(conn) = self.connection.as_mut() {
                    if let Ok(resize_cmd) = encode_refresh_client_size(Some(&window_id), size) {
                        let _ = conn.write_command(&resize_cmd, PendingCommand::Ignore);
                    }
                    if let Ok(capture_cmd) = encode_capture_pane(&pane_id) {
                        let _ = conn.write_command(
                            &capture_cmd,
                            PendingCommand::CapturePane { session_id },
                        );
                    }
                }
                if pane.is_dead {
                    self.emit_event(SessionOutputEvent::Exited {
                        session_id,
                        exit_code: pane.dead_status,
                    });
                }
                let _ = reply_tx.send(Ok(()));
            }
            WorkerCommand::WriteInput {
                session_id,
                bytes,
                reply_tx,
            } => {
                let Some(bound) = self.sessions_by_id.get(&session_id) else {
                    let _ = reply_tx.send(Err(CoreError::UnknownSession(session_id)));
                    return;
                };
                let commands = match encode_send_keys_hex(&bound.pane_id, &bytes) {
                    Ok(cmds) => cmds,
                    Err(err) => {
                        let _ = reply_tx.send(Err(CoreError::from(err)));
                        return;
                    }
                };
                let Some(conn) = self.connection.as_mut() else {
                    let _ = reply_tx.send(Err(CoreError::backend(
                        "write remote input",
                        format!("remote host {} is reconnecting", self.host_config.id),
                    )));
                    return;
                };
                for cmd in commands {
                    if let Err(err) = conn.write_command(&cmd, PendingCommand::Ignore) {
                        let msg = err.to_string();
                        self.drop_active_connection(&msg);
                        let _ = reply_tx.send(Err(err));
                        return;
                    }
                }
                let _ = reply_tx.send(Ok(()));
            }
            WorkerCommand::ResizeSession {
                session_id,
                size,
                reply_tx,
            } => {
                let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                    let _ = reply_tx.send(Err(CoreError::UnknownSession(session_id)));
                    return;
                };
                bound.size = size;
                let window_id = bound.window_id.clone();
                if let Some(conn) = self.connection.as_mut() {
                    match encode_refresh_client_size(Some(&window_id), size) {
                        Ok(cmd) => {
                            if let Err(err) = conn.write_command(&cmd, PendingCommand::Ignore) {
                                let msg = err.to_string();
                                self.drop_active_connection(&msg);
                                let _ = reply_tx.send(Err(err));
                                return;
                            }
                        }
                        Err(err) => {
                            let _ = reply_tx.send(Err(CoreError::from(err)));
                            return;
                        }
                    }
                }
                let _ = reply_tx.send(Ok(()));
            }
            WorkerCommand::CloseSession {
                session_id,
                reply_tx,
            } => {
                let Some(bound) = self.sessions_by_id.remove(&session_id) else {
                    let _ = reply_tx.send(Err(CoreError::UnknownSession(session_id)));
                    return;
                };
                self.session_by_pane.remove(&bound.pane_id);
                self.closed_panes.insert(bound.pane_id.clone());
                if let Some(conn) = self.connection.as_mut()
                    && let Ok(cmd) = encode_kill_pane(&bound.pane_id)
                {
                    let _ = conn.write_command(&cmd, PendingCommand::Ignore);
                }
                let _ = reply_tx.send(Ok(()));
            }
            WorkerCommand::Shutdown => {}
        }
    }

    fn handle_wire_event(&mut self, event: TmuxControlEvent) {
        match event {
            TmuxControlEvent::Output { pane_id, bytes }
            | TmuxControlEvent::ExtendedOutput { pane_id, bytes, .. } => {
                if let Some(&session_id) = self.session_by_pane.get(&pane_id) {
                    let clean_bytes = unwrap_tmux_passthrough_sequences(&bytes);
                    self.emit_event(SessionOutputEvent::Output {
                        session_id,
                        bytes: clean_bytes,
                    });
                }
            }
            TmuxControlEvent::CommandResponse(block) => {
                self.handle_command_response(block);
            }
            TmuxControlEvent::Pause { pane_id } => {
                if let Ok(recovery_cmds) = self.flow.on_pause(&pane_id) {
                    let target_session = self.session_by_pane.get(&pane_id).copied();
                    if let Some(conn) = self.connection.as_mut() {
                        for cmd in recovery_cmds {
                            let pending = if cmd.starts_with("capture-pane ") {
                                match target_session {
                                    Some(session_id) => PendingCommand::CapturePane { session_id },
                                    None => PendingCommand::Ignore,
                                }
                            } else {
                                PendingCommand::Ignore
                            };
                            if let Err(err) = conn.write_command(&cmd, pending) {
                                let msg = err.to_string();
                                self.drop_active_connection(&msg);
                                break;
                            }
                        }
                    }
                }
            }
            TmuxControlEvent::Continue { pane_id } => {
                self.flow.on_continue(&pane_id);
            }
            TmuxControlEvent::WindowAdd { .. }
            | TmuxControlEvent::WindowClose { .. }
            | TmuxControlEvent::WindowRenamed { .. }
            | TmuxControlEvent::SessionsChanged => {
                self.trigger_liveness_poll();
            }
            TmuxControlEvent::Exit { reason } => {
                let message = reason.unwrap_or_else(|| "tmux control client exited".to_string());
                self.drop_active_connection(&message);
            }
            TmuxControlEvent::ControlModeEntered
            | TmuxControlEvent::ControlModeExited
            | TmuxControlEvent::LayoutChange(_)
            | TmuxControlEvent::SessionChanged { .. }
            | TmuxControlEvent::SessionRenamed { .. }
            | TmuxControlEvent::Other { .. } => {}
        }
    }

    fn handle_command_response(&mut self, block: TmuxCommandBlock) {
        if !block.is_client_command() {
            return;
        }
        let pending = self
            .connection
            .as_mut()
            .and_then(|conn| conn.pending_commands.pop_front());

        match pending {
            Some(PendingCommand::ListPanes) => {
                if !block.is_error
                    && let Ok(panes) = parse_pane_list(&block.lines)
                {
                    self.reconcile_panes(panes);
                }
            }
            Some(PendingCommand::CapturePane { session_id }) => {
                if !block.is_error {
                    let replay = format_capture_pane_replay(&block.lines);
                    if !replay.is_empty() {
                        self.emit_event(SessionOutputEvent::Output {
                            session_id,
                            bytes: replay,
                        });
                    }
                }
            }
            Some(PendingCommand::SpawnWindow {
                session_id,
                size,
                reply_tx,
            }) => {
                if block.is_error {
                    let _ = reply_tx.send(Err(CoreError::backend(
                        "tmux new-window",
                        block.lines.join("\n"),
                    )));
                    return;
                }
                match parse_pane_list(&block.lines) {
                    Ok(mut panes) if !panes.is_empty() => {
                        let pane = panes.remove(0);
                        let pane_id = pane.pane_id.clone();
                        let window_id = pane.window_id.clone();
                        self.announced_panes.insert(pane_id.clone());
                        self.session_by_pane.insert(pane_id.clone(), session_id);
                        self.sessions_by_id.insert(
                            session_id,
                            BoundPane {
                                pane_id: pane_id.clone(),
                                window_id: window_id.clone(),
                                size,
                                exited: pane.is_dead,
                            },
                        );
                        if let Some(conn) = self.connection.as_mut() {
                            if let Ok(remain_cmd) = encode_set_remain_on_exit(&pane_id, true) {
                                let _ = conn.write_command(&remain_cmd, PendingCommand::Ignore);
                            }
                            if let Ok(resize_cmd) =
                                encode_refresh_client_size(Some(&window_id), size)
                            {
                                let _ = conn.write_command(&resize_cmd, PendingCommand::Ignore);
                            }
                        }
                        let _ = reply_tx.send(Ok(()));
                    }
                    Ok(_) => {
                        let _ = reply_tx.send(Err(CoreError::backend(
                            "tmux new-window",
                            "tmux returned empty pane metadata",
                        )));
                    }
                    Err(err) => {
                        let _ = reply_tx.send(Err(CoreError::from(err)));
                    }
                }
            }
            Some(PendingCommand::Ignore) | None => {}
        }
    }

    fn reconcile_panes(&mut self, panes: Vec<TmuxPaneInfo>) {
        let mut live_pane_ids = HashSet::with_capacity(panes.len());

        for pane in panes {
            live_pane_ids.insert(pane.pane_id.clone());

            if let Some(&session_id) = self.session_by_pane.get(&pane.pane_id) {
                if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                    bound.window_id = pane.window_id.clone();
                    if pane.is_dead && !bound.exited {
                        bound.exited = true;
                        self.emit_event(SessionOutputEvent::Exited {
                            session_id,
                            exit_code: pane.dead_status,
                        });
                    }
                }
                continue;
            }

            if self.host_config.adopt_existing_sessions
                && !pane.is_dead
                && !self.closed_panes.contains(&pane.pane_id)
                && self.announced_panes.insert(pane.pane_id.clone())
            {
                let discovered = DiscoveredRemotePane {
                    host_id: self.host_config.id.clone(),
                    pane,
                };
                if let Err(TrySendError::Full(_)) = self.discovered_tx.try_send(discovered) {
                    // Allow retry on the next list-panes refresh if discovery queue was full.
                }
            }
        }

        // Any bound pane that disappeared completely (e.g. remain-on-exit off) transitioned to exited.
        let disappeared: Vec<SessionId> = self
            .sessions_by_id
            .iter()
            .filter(|(_, bound)| !bound.exited && !live_pane_ids.contains(&bound.pane_id))
            .map(|(&session_id, _)| session_id)
            .collect();

        for session_id in disappeared {
            if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                bound.exited = true;
            }
            self.emit_event(SessionOutputEvent::Exited {
                session_id,
                exit_code: None,
            });
        }
    }

    fn trigger_liveness_poll(&mut self) {
        self.last_liveness_poll = Instant::now();
        if let Some(conn) = self.connection.as_mut()
            && let Err(err) = conn.write_command(&encode_list_panes(), PendingCommand::ListPanes)
        {
            let msg = err.to_string();
            self.drop_active_connection(&msg);
        }
    }

    fn time_until_next_liveness_poll(&self) -> Duration {
        let elapsed = self.last_liveness_poll.elapsed();
        self.liveness_poll_interval.saturating_sub(elapsed)
    }

    fn emit_event(&self, event: SessionOutputEvent) {
        let _ = self.event_tx.try_send(event);
    }

    fn set_status(&self, new_status: RemoteConnectionStatus) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = new_status;
        }
    }
}

fn format_capture_pane_replay(lines: &[String]) -> Vec<u8> {
    let mut end = lines.len();
    while end > 0 && lines[end - 1].is_empty() {
        end -= 1;
    }
    if end == 0 {
        return Vec::new();
    }
    let mut output = Vec::new();
    for (idx, line) in lines[..end].iter().enumerate() {
        output.extend_from_slice(line.as_bytes());
        if idx + 1 < end {
            output.extend_from_slice(b"\r\n");
        }
    }
    output
}

/// Composes the local macOS PTY backend with zero or more remote SSH `tmux -C` backends
/// behind the unchanged `SessionBackend` trait.
pub struct MultiHostSessionBackend {
    local_host_id: HostId,
    local: LocalPtySessionBackend,
    remotes: HashMap<HostId, RemoteTmuxSessionBackend>,
    session_hosts: HashMap<SessionId, HostId>,
}

impl MultiHostSessionBackend {
    /// Creates a multi-host Session router anchored on `local_host_id`.
    pub fn new(local_host_id: HostId, local: LocalPtySessionBackend) -> Self {
        Self {
            local_host_id,
            local,
            remotes: HashMap::new(),
            session_hosts: HashMap::new(),
        }
    }

    /// Registers a remote SSH `tmux` backend for `host_id`.
    pub fn add_remote_host(&mut self, host_id: HostId, backend: RemoteTmuxSessionBackend) {
        self.remotes.insert(host_id, backend);
    }

    /// Returns the live connection status for a configured remote Host, if registered.
    pub fn remote_connection_status(&self, host_id: &HostId) -> Option<RemoteConnectionStatus> {
        self.remotes
            .get(host_id)
            .map(RemoteTmuxSessionBackend::connection_status)
    }

    /// Drains newly discovered pre-existing remote `tmux` panes across all remote Hosts.
    pub fn drain_discovered_panes(&mut self) -> Vec<DiscoveredRemotePane> {
        let mut discovered = Vec::new();
        let mut host_ids: Vec<HostId> = self.remotes.keys().cloned().collect();
        host_ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        for host_id in host_ids {
            if let Some(remote) = self.remotes.get_mut(&host_id) {
                discovered.extend(remote.drain_discovered_panes());
            }
        }
        discovered
    }

    /// Binds a local `SessionId` to a discovered remote `tmux` pane on its owning Host.
    pub fn adopt_remote_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let remote = self
            .remotes
            .get_mut(&discovered.host_id)
            .ok_or_else(|| CoreError::UnknownHost(discovered.host_id.clone()))?;
        remote.adopt_pane(session_id, discovered, size)?;
        self.session_hosts
            .insert(session_id, discovered.host_id.clone());
        Ok(())
    }
}

impl SessionBackend for MultiHostSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        let session_id = config.session_id;
        let host_id = config.host_id.clone();

        if host_id == self.local_host_id {
            self.local.spawn_session(config)?;
        } else {
            let remote = self
                .remotes
                .get_mut(&host_id)
                .ok_or_else(|| CoreError::UnknownHost(host_id.clone()))?;
            remote.spawn_session(config)?;
        }

        self.session_hosts.insert(session_id, host_id);
        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        if host_id == self.local_host_id {
            self.local.write_input(session_id, bytes)
        } else {
            let remote = self
                .remotes
                .get_mut(&host_id)
                .ok_or(CoreError::UnknownHost(host_id))?;
            remote.write_input(session_id, bytes)
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        if host_id == self.local_host_id {
            self.local.resize_session(session_id, size)
        } else {
            let remote = self
                .remotes
                .get_mut(&host_id)
                .ok_or(CoreError::UnknownHost(host_id))?;
            remote.resize_session(session_id, size)
        }
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .remove(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if host_id == self.local_host_id {
            self.local.close_session(session_id)
        } else {
            let remote = self
                .remotes
                .get_mut(&host_id)
                .ok_or(CoreError::UnknownHost(host_id))?;
            remote.close_session(session_id)
        }
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        let mut events = self.local.poll_events();
        for remote in self.remotes.values_mut() {
            events.extend(remote.poll_events());
        }
        events
    }
}
