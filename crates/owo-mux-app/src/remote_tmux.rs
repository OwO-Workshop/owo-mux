use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{
    self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError,
};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_mux_core::{
    ActivePtyPidSnapshot, CoreError, EchoLatencyEstimator, EchoLatencySummary, HostId,
    LocalHostConfig, OSC_7501_CAPABILITY_RESPONSE, OWO_MUX_SESSION_ID_ENV, RemoteHostConfig,
    SessionBackend, SessionId, SessionMetadataSnapshot, SessionOutputEvent, SessionProcessLiveness,
    SessionSpawnConfig, TerminalSize, TmuxCommandBlock, TmuxControlEvent, TmuxControlParser,
    TmuxFlowController, TmuxPaneInfo, TmuxPaneModes, TmuxPassthroughUnwrapper,
    build_remote_tmux_command, build_ssh_control_args, compute_redraw_bounce_size,
    default_control_socket_path_checked, encode_capture_pane, encode_detach_client,
    encode_kill_pane, encode_list_panes, encode_new_window, encode_new_window_with_env,
    encode_pane_modes_query, encode_refresh_client_pause_after, encode_refresh_client_size,
    encode_send_keys_hex, encode_set_remain_on_exit, is_echo_probe_input, is_idle_shell_command,
    parse_pane_list, parse_pane_modes, parse_pane_row, prepare_ssh_control_socket_dir,
    validate_pane_id, validate_window_id,
};

use crate::agent_shim::zsh_shim_env;
use crate::control_socket::{PtyPidProvider, PtySessionPidProvider};
use crate::local_pty::{
    DEFAULT_COLORTERM, DEFAULT_TERM_PROGRAM, DEFAULT_UTF8_LANG, LocalPtySessionBackend,
    default_scrubbed_env_vars,
};
use crate::macos_qos::{ThreadQosClass, apply_thread_qos, sync_thread_qos_for_active};
use crate::wakeup::WakeupSignal;

/// Read buffer size (64 KiB) for streaming `tmux -C` stdout over local sockets or SSH.
const TMUX_READ_BUFFER_BYTES: usize = 65_536;
/// Bounded command queue from UI/SessionBackend calls into the remote worker.
const MAX_QUEUED_WORKER_COMMANDS: usize = 256;
/// Bounded per-Session output queue depth isolating background panes from blocking the active Session.
const MAX_QUEUED_REMOTE_CHUNKS_PER_SESSION: usize = 128;
/// Maximum coalesced output bytes accumulated per pane before flushing one chunk to its bounded channel (`PROG-051`).
const MAX_COALESCED_WORKER_OUTPUT_BYTES: usize = 64 * 1024;
/// Output bytes a pane may park in its worker-side backlog while its channel is full before falling back to a `capture-pane` resync (32 MiB).
const MAX_BACKLOGGED_REMOTE_BYTES_PER_SESSION: usize = 32 * 1024 * 1024;
/// Worker wait between retries of a non-empty pane backlog, about one 60 Hz frame.
const OUTPUT_BACKLOG_RETRY_INTERVAL: Duration = Duration::from_millis(16);
/// Maximum ready `worker_rx` inputs drained per worker cycle before servicing timers, redraws, and wakeup (`PROG-051`).
const MAX_WORKER_INPUTS_PER_DRAIN_CYCLE: usize = 64;
/// Bounded queue of newly discovered pre-existing remote `tmux` panes awaiting adoption.
const MAX_QUEUED_DISCOVERED_PANES: usize = 128;
/// Maximum active-Session chunks drained and coalesced per UI poll tick.
const MAX_ACTIVE_REMOTE_CHUNKS_PER_POLL: usize = 64;
/// Maximum combined background-Session chunks drained per UI poll tick across round-robin panes.
const MAX_BACKGROUND_REMOTE_CHUNKS_PER_POLL: usize = 64;
/// Output bytes drained per backend poll tick across all its `tmux` Sessions (about 512 KiB) so main-thread VT parsing stays under about 4 ms per frame.
const MAX_REMOTE_OUTPUT_BYTES_PER_POLL: usize = 512 * 1024;
/// Initial reconnect backoff after an unexpected socket drop or laptop wake.
const DEFAULT_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// Upper bound on exponential reconnect backoff so recovery stays fast after lid-open wake.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
/// Multiplier applied to reconnect backoff after each consecutive failed attempt.
const RECONNECT_BACKOFF_MULTIPLIER: u32 = 2;
/// Base interval for refreshing `list-panes -s` while any pane is active (`1 s`, `PROG-051`).
const DEFAULT_PANE_LIVENESS_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Exponential multiplier doubling the idle `list-panes -s` interval after each all-idle poll (`PROG-051`).
const IDLE_PANE_POLL_BACKOFF_MULTIPLIER: u32 = 2;
/// Maximum idle backoff factor relative to the base poll interval (`1 s -> 2 s -> 4 s -> 8 s`, `PROG-051`).
const IDLE_PANE_POLL_MAX_MULTIPLIER: u32 = 8;
/// Longest a `new-window` reply may go without forward command-stream progress before the control stream counts as stalled and reconnects.
const SPAWN_REPLY_DEADLINE: Duration = Duration::from_secs(15);
/// Slice sleep used while backing off so `Drop` wakes and joins cleanly without blocking.
const BACKOFF_SLEEP_SLICE: Duration = Duration::from_millis(25);
/// Grace period waiting for `ssh` to exit cleanly after `detach-client` before sending `SIGKILL`.
const SSH_DETACH_GRACE_PERIOD: Duration = Duration::from_millis(200);
/// Poll slice while waiting for `ssh` exit during clean detach.
const SSH_DETACH_POLL_SLICE: Duration = Duration::from_millis(20);
/// Maximum diagnostic bytes captured from child stderr for connection failure messages.
const MAX_STDERR_DIAGNOSTIC_BYTES: usize = 1024;
/// Chunk size read per iteration when draining bounded diagnostic stderr from transport children (`PROG-051`).
const STDERR_READ_CHUNK_BYTES: usize = 256;
/// Bounded per-pane input queue cap (64 KiB) held during SSH disconnect/reconnect before erroring.
const MAX_PENDING_RECONNECT_INPUT_BYTES: usize = 64 * 1024;
/// ANSI sequence resetting SGR, clearing scrollback + visible screen, and homing cursor before full resync.
const TERMINAL_FULL_RESYNC_PREFIX: &[u8] = b"\x1b[0m\x1b[3J\x1b[2J\x1b[H";
/// ANSI sequence entering alt-screen, resetting SGR/insert/wrap, clearing alt-screen, and homing cursor.
const TERMINAL_ALT_SCREEN_RESYNC_PREFIX: &[u8] = b"\x1b[?1049h\x1b[0m\x1b[4l\x1b[?7h\x1b[2J\x1b[H";
/// ANSI sequence leaving alt-screen, resetting SGR/insert/wrap, clearing scrollback + screen, and homing cursor.
const TERMINAL_NORMAL_SCREEN_RESYNC_PREFIX: &[u8] =
    b"\x1b[?1049l\x1b[0m\x1b[4l\x1b[?7h\x1b[3J\x1b[2J\x1b[H";
/// Ordered `tmux` binary candidates checked explicitly so macOS `.app` bundles work under minimal `launchd` `PATH`.
const LOCAL_TMUX_BINARY_CANDIDATES: [&str; 3] =
    ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "tmux"];
/// Minimum supported local `tmux` version `(3, 2)` required for `pause-after`, `refresh-client -C`, and `-f` control flags.
const MIN_LOCAL_TMUX_VERSION: (u32, u32) = (3, 2);
/// Scrollback buffer depth configured on the dedicated `owo-mux-local` `tmux` server (`PROG-051`).
const LOCAL_TMUX_HISTORY_LIMIT: u32 = 50_000;
/// Upper bound on synchronous local `tmux` version/bootstrap probes so a wedged socket falls back instead of hanging startup.
const LOCAL_TMUX_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Grace period waiting for the worker thread to emit `detach-client` and exit before forcing transport teardown.
const WORKER_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_millis(250);
/// Initial FIFO drain slice in `finish_shutdown` before setting `shutdown_flag` so queued `CloseSession` commands complete first.
const WORKER_FIFO_SHUTDOWN_SLICE: Duration = Duration::from_millis(120);
/// Poll interval while waiting for graceful worker exit during `shutdown`.
const WORKER_SHUTDOWN_POLL_SLICE: Duration = Duration::from_millis(10);
/// Delay between `tmux` bounce `refresh-client -C` and restoring exact dimensions so `SIGWINCH` does not coalesce.
const TMUX_REDRAW_RESTORE_DELAY: Duration = Duration::from_millis(40);
/// Settle delay after restoring `tmux` dimensions so full-screen TUIs finish repainting before `capture-pane`.
const TMUX_REDRAW_CAPTURE_DELAY: Duration = Duration::from_millis(50);
/// Minimum consecutive remote reconnect attempts before startup considers an unreachable Host settled for local fallback (`PROG-051`).
const MIN_RECONNECT_ATTEMPTS_FOR_FALLBACK: u32 = 2;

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
        let window_name = self.pane.window_name.trim();
        let session_name = self.pane.session_name.trim();
        if !window_name.is_empty() && !session_name.is_empty() && window_name != session_name {
            format!("{session_name}:{window_name}")
        } else if !window_name.is_empty() {
            window_name.to_string()
        } else if !session_name.is_empty() {
            session_name.to_string()
        } else {
            format!("tmux {}", self.pane.pane_id)
        }
    }
}

type ShutdownHook = Box<dyn FnOnce() + Send>;
type SharedShutdownHook = Arc<Mutex<Option<ShutdownHook>>>;

/// Active bidirectional byte stream returned by a `TmuxTransport` implementation.
pub struct TmuxTransportConnection {
    /// Writable control-mode command stream (`tmux -C` stdin).
    pub stdin: Box<dyn Write + Send>,
    /// Readable control-mode event stream (`tmux -C` stdout).
    pub stdout: Box<dyn Read + Send>,
    /// Gracefully terminates or unblocks the underlying local transport process/stream.
    pub shutdown: Box<dyn FnOnce() + Send>,
}

/// Transport seam connecting `RemoteTmuxSessionBackend` to `tmux` Control Mode (`PROG-043`).
pub trait TmuxTransport: Send + 'static {
    /// Opens a fresh `tmux -C` control-mode stream (over OpenSSH `ControlPersist` in production).
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError>;
}

/// Behavior policy configuring a `RemoteTmuxSessionBackend` for shared remote servers vs dedicated local `tmux`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemoteTmuxOptions {
    /// When `true`, `close_session` sends `kill-pane` even for panes adopted at startup (`owo-mux-local`).
    /// When `false`, closing an adopted pane detaches locally so shared remote panes remain alive.
    pub kill_adopted_on_close: bool,
    /// When `true`, configures isolated server/session options on connect and sets `remain-on-exit on` on adopted panes.
    pub configure_isolated_server: bool,
}

impl RemoteTmuxOptions {
    /// Returns the dedicated local persistent `tmux` policy (`kill_adopted_on_close` + isolated server options).
    pub const fn local_persistent() -> Self {
        Self {
            kill_adopted_on_close: true,
            configure_isolated_server: true,
        }
    }
}

/// Parses a `tmux -V` version line (for example `"tmux 3.2a"` or `"tmux next-3.5"`) into `(major, minor)`.
pub fn parse_tmux_version(version_output: &str) -> Option<(u32, u32)> {
    let mut tokens = version_output.split_whitespace();
    if tokens.next()? != "tmux" {
        return None;
    }
    let raw_version = tokens.next()?;
    let stripped = raw_version.strip_prefix("next-").unwrap_or(raw_version);
    let (major_str, minor_raw) = stripped.split_once('.')?;
    if major_str.is_empty() || !major_str.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let minor_digits_len = minor_raw
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if minor_digits_len == 0 {
        return None;
    }
    let major = major_str.parse::<u32>().ok()?;
    let minor = minor_raw[..minor_digits_len].parse::<u32>().ok()?;
    Some((major, minor))
}

/// Returns `true` when `version` meets or exceeds the minimum local `tmux` version (`3.2`).
pub const fn is_supported_local_tmux_version(version: (u32, u32)) -> bool {
    version.0 > MIN_LOCAL_TMUX_VERSION.0
        || (version.0 == MIN_LOCAL_TMUX_VERSION.0 && version.1 >= MIN_LOCAL_TMUX_VERSION.1)
}

/// Probes `candidates` in order using `run_version_probe` and returns the first `tmux >= 3.2` binary and version.
pub fn probe_local_tmux_binary_from<F>(
    candidates: &[&str],
    mut run_version_probe: F,
) -> Result<(String, (u32, u32)), CoreError>
where
    F: FnMut(&str) -> Result<String, CoreError>,
{
    let mut unsupported_version_diagnostic: Option<String> = None;
    let mut last_diagnostic = String::from("no tmux candidate found");
    for &candidate in candidates {
        match run_version_probe(candidate) {
            Ok(stdout) => match parse_tmux_version(&stdout) {
                Some(version) if is_supported_local_tmux_version(version) => {
                    return Ok((candidate.to_string(), version));
                }
                Some((major, minor)) => {
                    let message = format!(
                        "{candidate} is tmux {major}.{minor}, requires >= {}.{}",
                        MIN_LOCAL_TMUX_VERSION.0, MIN_LOCAL_TMUX_VERSION.1
                    );
                    unsupported_version_diagnostic.get_or_insert(message.clone());
                    last_diagnostic = message;
                }
                None => {
                    last_diagnostic = format!(
                        "{candidate} returned unrecognized version output: {:?}",
                        stdout.trim()
                    );
                }
            },
            Err(err) => {
                last_diagnostic = format!("{candidate}: {err}");
            }
        }
    }
    Err(CoreError::backend(
        "probe local tmux",
        unsupported_version_diagnostic.unwrap_or(last_diagnostic),
    ))
}

/// Runs a short-lived subprocess with a hard wall-clock timeout so a wedged local `tmux` socket cannot hang startup.
fn run_command_output_with_timeout(
    command: &mut Command,
    context: &str,
    timeout: Duration,
) -> Result<std::process::Output, CoreError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| CoreError::backend(context, err.to_string()))?;

    let deadline = Instant::now().checked_add(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = Vec::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_end(&mut stdout);
                }
                let mut stderr = Vec::new();
                if let Some(mut err_stream) = child.stderr.take() {
                    let _ = err_stream.read_to_end(&mut stderr);
                }
                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if deadline.is_none_or(|limit| Instant::now() >= limit) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CoreError::backend(
                        context,
                        format!("timed out after {} ms", timeout.as_millis()),
                    ));
                }
                thread::sleep(WORKER_SHUTDOWN_POLL_SLICE);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CoreError::backend(context, err.to_string()));
            }
        }
    }
}

/// Probes the standard macOS `tmux` locations (`Homebrew`, `/usr/local`, `PATH`) and verifies `tmux >= 3.2`.
pub fn probe_local_tmux_binary() -> Result<(String, (u32, u32)), CoreError> {
    probe_local_tmux_binary_from(&LOCAL_TMUX_BINARY_CANDIDATES, |candidate| {
        let mut command = Command::new(candidate);
        command.arg("-V");
        let output = run_command_output_with_timeout(
            &mut command,
            &format!("run {candidate} -V"),
            LOCAL_TMUX_PROBE_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(CoreError::backend(
                format!("run {candidate} -V"),
                format!("exited with status {}", output.status),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

/// Returns the isolated server and session configuration commands sent on connect to `owo-mux-local`.
pub fn build_local_tmux_server_init_commands() -> Vec<String> {
    vec![
        "set-option -g allow-passthrough on\n".to_string(),
        "set-option -s default-terminal tmux-256color\n".to_string(),
        "set-option -s terminal-features '*:RGB:extkeys'\n".to_string(),
        "set-option -s set-clipboard on\n".to_string(),
        format!("set-option -g history-limit {LOCAL_TMUX_HISTORY_LIMIT}\n"),
        "set-option -g remain-on-exit on\n".to_string(),
    ]
}

/// Applies scrubbed parent env vars, UTF-8 locale fallback, terminal metadata, and `$HOME` cwd to a local `tmux` command.
fn configure_local_tmux_command(command: &mut Command, scrubbed_env_vars: &[String]) {
    for env_key in scrubbed_env_vars {
        command.env_remove(env_key);
    }
    if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
        command.env("LANG", DEFAULT_UTF8_LANG);
    }
    command.env("COLORTERM", DEFAULT_COLORTERM);
    command.env("TERM_PROGRAM", DEFAULT_TERM_PROGRAM);
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_dir() {
            command.current_dir(trimmed);
        }
    }
}

/// Wraps a spawned `tmux -C` or `ssh -T` child process into a `TmuxTransportConnection` with bounded stderr draining (`RULE-027`).
fn transport_connection_from_child(
    mut child: Child,
    context: &str,
    stderr_thread_name: String,
    log_prefix: String,
) -> Result<TmuxTransportConnection, CoreError> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| CoreError::backend(context, "child process missing piped stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::backend(context, "child process missing piped stdout"))?;

    if let Some(mut stderr) = child.stderr.take() {
        let thread_log_prefix = log_prefix.clone();
        if let Err(err) = thread::Builder::new()
            .name(stderr_thread_name)
            .spawn(move || {
                apply_thread_qos(ThreadQosClass::Background);
                let mut captured = Vec::new();
                let mut chunk = [0_u8; STDERR_READ_CHUNK_BYTES];
                loop {
                    match stderr.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => {
                            let remaining =
                                MAX_STDERR_DIAGNOSTIC_BYTES.saturating_sub(captured.len());
                            if remaining > 0 {
                                captured.extend_from_slice(&chunk[..count.min(remaining)]);
                            }
                        }
                    }
                }
                let message = String::from_utf8_lossy(&captured);
                let trimmed = message.trim();
                if !trimmed.is_empty() {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "remote_tmux",
                        None,
                        None,
                        &format!("{thread_log_prefix} stderr: {trimmed}"),
                    );
                }
            })
        {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "remote_tmux",
                None,
                None,
                &format!("{log_prefix} failed to spawn stderr drain thread: {err}"),
            );
        }
    }

    Ok(TmuxTransportConnection {
        stdin: Box::new(stdin),
        stdout: Box::new(stdout),
        shutdown: Box::new(move || terminate_child_gracefully(child)),
    })
}

/// Local non-SSH `TmuxTransport` driving an isolated `tmux -L <socket> -C` server on the local Host.
pub struct LocalTmuxTransport {
    /// Resolved local `tmux` executable path verified to be `>= 3.2`.
    tmux_binary: String,
    /// Isolated `-L <socket>` server name.
    socket_name: String,
    /// Target `tmux` session name attached or created inside `socket_name`.
    session_name: String,
    /// Pre-opened initial `-C` stream handed out on the first `connect()` call and cleaned up on `Drop`.
    initial_connection: Option<TmuxTransportConnection>,
    /// Universal base + configured `[agents.*].scrub_env` parent environment variables removed from local `tmux` commands.
    scrubbed_env_vars: Vec<String>,
    /// Live PID of the isolated local `tmux -L <socket>` server (`0` when not yet started), used for PTY ancestry enforcement.
    server_pid: Arc<AtomicU32>,
}

impl LocalTmuxTransport {
    /// Validates `socket_name`/`session_name`, probes local `tmux >= 3.2`, bootstraps the isolated server, and opens `-C`.
    pub fn probe_and_connect(
        socket_name: impl Into<String>,
        session_name: impl Into<String>,
    ) -> Result<Self, CoreError> {
        Self::probe_and_connect_with_bootstrap(socket_name, session_name, true)
            .map(|(transport, _)| transport)
    }

    /// Validates `socket_name`/`session_name` and probes local `tmux >= 3.2`, attaching immediately if
    /// the isolated session already exists or bootstrapping a new session only when `bootstrap_if_missing` is `true`.
    ///
    /// Returns `(transport, connected_to_session)` where `connected_to_session` is `false` when no
    /// local session existed and `bootstrap_if_missing` was `false` so the worker can start idle.
    pub fn probe_and_connect_with_bootstrap(
        socket_name: impl Into<String>,
        session_name: impl Into<String>,
        bootstrap_if_missing: bool,
    ) -> Result<(Self, bool), CoreError> {
        Self::probe_and_connect_with_bootstrap_and_scrub_env(
            socket_name,
            session_name,
            bootstrap_if_missing,
            default_scrubbed_env_vars(),
        )
    }

    /// Validates `socket_name`/`session_name`, probes local `tmux >= 3.2`, and connects while scrubbing `scrubbed_env_vars`.
    pub fn probe_and_connect_with_bootstrap_and_scrub_env(
        socket_name: impl Into<String>,
        session_name: impl Into<String>,
        bootstrap_if_missing: bool,
        scrubbed_env_vars: Vec<String>,
    ) -> Result<(Self, bool), CoreError> {
        let socket_name = socket_name.into();
        let session_name = session_name.into();
        let validation_config = LocalHostConfig {
            tmux_socket: socket_name.clone(),
            tmux_session: session_name.clone(),
            ..Default::default()
        };
        validation_config.validate().map_err(CoreError::from)?;

        let (tmux_binary, _version) = probe_local_tmux_binary()?;
        let mut transport = Self {
            tmux_binary,
            socket_name,
            session_name,
            initial_connection: None,
            scrubbed_env_vars,
            server_pid: Arc::new(AtomicU32::new(0)),
        };
        if !transport.has_existing_session()? {
            if !bootstrap_if_missing {
                return Ok((transport, false));
            }
            transport.ensure_session_started()?;
        }
        transport.refresh_server_pid();
        let initial = transport.spawn_connection()?;
        transport.initial_connection = Some(initial);
        Ok((transport, true))
    }

    /// Returns the shared atomic handle tracking the isolated local `tmux` server PID (`0` when idle).
    pub(crate) fn server_pid_handle(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.server_pid)
    }

    /// Queries the isolated local `tmux -L <socket>` server's PID via `display-message -p '#{pid}'` and stores it atomically.
    fn refresh_server_pid(&self) {
        let mut pid_cmd = Command::new(&self.tmux_binary);
        pid_cmd.args(["-L", &self.socket_name, "display-message", "-p", "#{pid}"]);
        configure_local_tmux_command(&mut pid_cmd, &self.scrubbed_env_vars);
        if let Ok(output) = run_command_output_with_timeout(
            &mut pid_cmd,
            &format!("query local tmux server pid ({})", self.socket_name),
            LOCAL_TMUX_PROBE_TIMEOUT,
        ) && output.status.success()
            && let Ok(raw) = std::str::from_utf8(&output.stdout)
            && let Ok(pid) = raw.trim().parse::<u32>()
            && pid > 0
        {
            self.server_pid.store(pid, Ordering::Release);
        }
    }

    /// Returns `true` when `self.session_name` already exists on `self.socket_name` using exact `=` matching.
    fn has_existing_session(&self) -> Result<bool, CoreError> {
        let exact_target = format!("={}", self.session_name);
        let mut check_cmd = Command::new(&self.tmux_binary);
        check_cmd.args(["-L", &self.socket_name, "has-session", "-t", &exact_target]);
        configure_local_tmux_command(&mut check_cmd, &self.scrubbed_env_vars);
        let output = run_command_output_with_timeout(
            &mut check_cmd,
            &format!("check local tmux session ({})", self.socket_name),
            LOCAL_TMUX_PROBE_TIMEOUT,
        )?;
        Ok(output.status.success())
    }

    /// Ensures the isolated local `tmux` server and session exist with initial server options applied before `%0` spawns.
    fn ensure_session_started(&self) -> Result<(), CoreError> {
        if self.has_existing_session()? {
            return Ok(());
        }

        let history_limit = LOCAL_TMUX_HISTORY_LIMIT.to_string();
        let mut start_cmd = Command::new(&self.tmux_binary);
        start_cmd.args([
            "-L",
            &self.socket_name,
            "-f",
            "/dev/null",
            "start-server",
            ";",
            "set-option",
            "-s",
            "default-terminal",
            "tmux-256color",
            ";",
            "set-option",
            "-s",
            "terminal-features",
            "*:RGB:extkeys",
            ";",
            "set-option",
            "-s",
            "set-clipboard",
            "on",
            ";",
            "set-option",
            "-g",
            "history-limit",
            &history_limit,
            ";",
            "set-option",
            "-g",
            "remain-on-exit",
            "on",
            ";",
            "new-session",
            "-d",
            "-s",
            &self.session_name,
        ]);
        configure_local_tmux_command(&mut start_cmd, &self.scrubbed_env_vars);
        let output = run_command_output_with_timeout(
            &mut start_cmd,
            &format!("start local tmux server ({})", self.socket_name),
            LOCAL_TMUX_PROBE_TIMEOUT,
        )?;
        if !output.status.success() {
            if self.has_existing_session().unwrap_or(false) {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            let message = if detail.is_empty() {
                format!("tmux new-session exited with status {}", output.status)
            } else {
                detail.to_string()
            };
            return Err(CoreError::backend(
                format!("start local tmux server ({})", self.socket_name),
                message,
            ));
        }
        Ok(())
    }

    /// Spawns a local piped `tmux -L <socket> -f /dev/null -u -C new-session -A -s <session>` control client.
    fn spawn_connection(&self) -> Result<TmuxTransportConnection, CoreError> {
        let mut command = Command::new(&self.tmux_binary);
        command
            .args([
                "-L",
                &self.socket_name,
                "-f",
                "/dev/null",
                "-u",
                "-C",
                "new-session",
                "-A",
                "-s",
                &self.session_name,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_local_tmux_command(&mut command, &self.scrubbed_env_vars);

        let child = command.spawn().map_err(|err| {
            CoreError::backend(
                format!("spawn local tmux -C ({})", self.socket_name),
                err.to_string(),
            )
        })?;

        transport_connection_from_child(
            child,
            "local tmux transport",
            format!("owo-mux-local-tmux-stderr-{}", self.socket_name),
            format!("owo-mux local tmux ({})", self.socket_name),
        )
    }
}

impl Drop for LocalTmuxTransport {
    fn drop(&mut self) {
        if let Some(conn) = self.initial_connection.take() {
            drop(conn.stdin);
            (conn.shutdown)();
        }
    }
}

impl TmuxTransport for LocalTmuxTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        if let Some(conn) = self.initial_connection.take() {
            return Ok(conn);
        }
        self.ensure_session_started()?;
        self.refresh_server_pid();
        self.spawn_connection()
    }
}

/// Pure adaptive backoff state machine governing `tmux list-panes -s` polling cadence (`RULE-024`).
///
/// Holds `base_interval` (1 s in production) while any bound pane runs a foreground job or recent
/// I/O/topology activity occurred, doubles after consecutive all-idle polls up to `8x` base (8 s),
/// and resets immediately to `base_interval` on output, input writes, topology notifications, or reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveLivenessPollBackoff {
    base_interval: Duration,
    max_interval: Duration,
    current_interval: Duration,
    activity_since_last_poll: bool,
}

impl AdaptiveLivenessPollBackoff {
    /// Creates an adaptive poll backoff anchored at `base_interval` with an `8x` idle ceiling.
    pub fn new(base_interval: Duration) -> Self {
        let max_interval = base_interval
            .saturating_mul(IDLE_PANE_POLL_MAX_MULTIPLIER)
            .max(base_interval);
        Self {
            base_interval,
            max_interval,
            current_interval: base_interval,
            activity_since_last_poll: true,
        }
    }

    /// Returns the active polling interval currently in effect.
    pub const fn current_interval(&self) -> Duration {
        self.current_interval
    }

    /// Returns the fast base polling interval used while panes are active.
    pub const fn base_interval(&self) -> Duration {
        self.base_interval
    }

    /// Returns the maximum idle polling interval cap.
    pub const fn max_interval(&self) -> Duration {
        self.max_interval
    }

    /// Immediately resets the polling interval to `base_interval` and latches recent activity until the next poll completes.
    pub fn record_activity(&mut self) {
        self.current_interval = self.base_interval;
        self.activity_since_last_poll = true;
    }

    /// Resets the state machine after establishing a fresh `tmux -C` connection so the first timed poll stays at `base_interval`.
    pub fn reset(&mut self) {
        self.current_interval = self.base_interval;
        self.activity_since_last_poll = true;
    }

    /// Advances the backoff after a `list-panes -s` reconciliation pass finishes.
    ///
    /// Keeps `base_interval` when any bound pane is active or activity arrived since the last poll;
    /// otherwise doubles `current_interval` up to `max_interval`.
    pub fn on_poll_completed(&mut self, any_pane_active_or_changed: bool) {
        if any_pane_active_or_changed || self.activity_since_last_poll {
            self.current_interval = self.base_interval;
        } else {
            self.current_interval = self
                .current_interval
                .saturating_mul(IDLE_PANE_POLL_BACKOFF_MULTIPLIER)
                .min(self.max_interval);
        }
        self.activity_since_last_poll = false;
    }
}

/// Atomically cached Layer-2 liveness, working directory, and agent-detection metadata for a single `tmux` pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PaneRuntimeMetadata {
    /// Latest polled Layer-2 foreground job liveness (`false` when dead or at an idle shell).
    liveness: Option<SessionProcessLiveness>,
    /// Latest live `#{pane_current_path}` preserved across polls when omitted.
    working_directory: Option<String>,
    /// Latest live `#{pane_current_command}` (`None` when `pane.is_dead`).
    foreground_command: Option<String>,
    /// Latest live `#{pane_title}` (`None` when `pane.is_dead`).
    pane_title: Option<String>,
}

/// Derives Layer-2 `SessionProcessLiveness` from a polled `TmuxPaneInfo` snapshot (`RULE-027`).
fn liveness_from_pane(pane: &TmuxPaneInfo) -> Option<SessionProcessLiveness> {
    if pane.is_dead {
        return Some(SessionProcessLiveness {
            foreground_job_active: false,
        });
    }
    pane.current_command
        .as_deref()
        .map(|command| SessionProcessLiveness {
            foreground_job_active: !is_idle_shell_command(command),
        })
}

/// Builds an atomic `PaneRuntimeMetadata` snapshot from a polled `TmuxPaneInfo` row, preserving `previous_cwd` if absent.
///
/// Clears foreground command and pane title when `pane.is_dead` is `true` so exited panes
/// under `remain-on-exit` never resurrect a stale agent icon.
fn runtime_metadata_from_pane(
    pane: &TmuxPaneInfo,
    previous_cwd: Option<&str>,
) -> PaneRuntimeMetadata {
    let liveness = liveness_from_pane(pane);
    let working_directory = pane
        .working_directory
        .clone()
        .or_else(|| previous_cwd.map(ToString::to_string));
    if pane.is_dead {
        return PaneRuntimeMetadata {
            liveness,
            working_directory,
            foreground_command: None,
            pane_title: None,
        };
    }
    PaneRuntimeMetadata {
        liveness,
        working_directory,
        foreground_command: pane.current_command.clone(),
        pane_title: pane.pane_title.clone(),
    }
}

/// Real OpenSSH `ControlMaster`/`ControlPersist` transport (`ssh -T`, `Compression=no` on LAN).
struct SshTmuxTransport {
    host: RemoteHostConfig,
}

impl SshTmuxTransport {
    fn new(host: RemoteHostConfig) -> Self {
        Self { host }
    }
}

impl TmuxTransport for SshTmuxTransport {
    fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
        let remote_command = build_remote_tmux_command(&self.host).map_err(CoreError::from)?;
        let socket_path =
            default_control_socket_path_checked(&self.host).map_err(CoreError::from)?;
        let socket_str = socket_path.to_str().ok_or_else(|| {
            CoreError::backend(
                "resolve ssh control socket path",
                "SSH control socket path is not valid UTF-8",
            )
        })?;
        let ssh_args = build_ssh_control_args(&self.host, socket_str, &remote_command)
            .map_err(CoreError::from)?;
        prepare_ssh_control_socket_dir(&socket_path).map_err(CoreError::from)?;

        let child = Command::new("ssh")
            .args(&ssh_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                CoreError::backend(
                    format!("spawn ssh control transport for {}", self.host.id),
                    err.to_string(),
                )
            })?;

        transport_connection_from_child(
            child,
            "ssh transport",
            format!("owo-mux-ssh-stderr-{}", self.host.id),
            format!("owo-mux ssh ({})", self.host.id),
        )
    }
}

/// Waits up to `SSH_DETACH_GRACE_PERIOD` for the local control client (`ssh -T` or `tmux -C`) to exit after detach, then kills it.
fn terminate_child_gracefully(mut child: Child) {
    let deadline = Instant::now().checked_add(SSH_DETACH_GRACE_PERIOD);
    while deadline.is_some_and(|limit| Instant::now() < limit) {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => thread::sleep(SSH_DETACH_POLL_SLICE),
            Err(_) => break,
        }
    }
    // Only terminates the local client process; `tmux` server and SSH `ControlPersist` stay alive.
    let _ = child.kill();
    let _ = child.wait();
}

/// External commands forwarded from `RemoteTmuxSessionBackend` into the background `RemoteWorker` loop.
enum WorkerCommand {
    /// Spawns a new remote `tmux` window; failure is reported as `SessionOutputEvent::Error`.
    SpawnSession {
        config: SessionSpawnConfig,
        output_tx: SyncSender<Vec<u8>>,
    },
    /// Binds a local `SessionId` to a discovered pre-existing remote `tmux` pane and replays its buffer.
    AdoptPane {
        session_id: SessionId,
        pane: TmuxPaneInfo,
        size: TerminalSize,
        output_tx: SyncSender<Vec<u8>>,
    },
    /// Sends raw user bytes to the bound remote pane via `send-keys -H`.
    WriteInput {
        session_id: SessionId,
        bytes: Vec<u8>,
    },
    /// Updates the remote `tmux` window dimensions via `refresh-client -C`.
    ResizeSession {
        session_id: SessionId,
        size: TerminalSize,
    },
    /// Bounces `refresh-client -C` (`bounce -> size`) and captures pane contents to eliminate TUI desync/ghosting.
    ForceRedrawSession {
        session_id: SessionId,
        size: TerminalSize,
    },
    /// Triggers an immediate `list-panes -s` metadata poll for titles, CWDs, and agent detection.
    RefreshMetadata,
    /// Detaches an adopted pane or kills a OwO Mux-spawned pane (or force-kills any pane on Clear All) and cleans up local tracking.
    CloseSession {
        session_id: SessionId,
        force_kill: bool,
    },
}

impl WorkerCommand {
    /// Returns the Session a pane-bound command targets, so it can wait while that Session's spawn is in flight.
    fn pane_session_id(&self) -> Option<SessionId> {
        match self {
            Self::WriteInput { session_id, .. }
            | Self::ResizeSession { session_id, .. }
            | Self::ForceRedrawSession { session_id, .. }
            | Self::CloseSession { session_id, .. } => Some(*session_id),
            Self::SpawnSession { .. } | Self::AdoptPane { .. } | Self::RefreshMetadata => None,
        }
    }
}

/// Unified event channel consumed by `RemoteWorker::run`.
enum WorkerInput {
    /// External API command bounded by `MAX_QUEUED_WORKER_COMMANDS` via `queued_commands`.
    Command(Box<WorkerCommand>),
    /// Priority control-plane shutdown sentinel bypassing the command queue cap while staying FIFO with prior commands.
    Shutdown,
    /// Batched `tmux -C` wire events parsed from one `stdout.read()` or EOF flush, tagged with `generation`.
    WireBatch {
        generation: u64,
        events: Vec<TmuxControlEvent>,
    },
    /// Reader-thread EOF or protocol error tagged with its connection `generation`.
    Disconnected { generation: u64, reason: String },
}

/// In-flight client command awaiting its matching `%begin`/`%end` response block from `tmux -C`.
enum PendingCommand {
    /// Fire-and-forget command whose `%end` block is discarded.
    Ignore,
    /// `list-panes -s` poll whose output reconciles liveness, working directories, and pane discovery.
    ListPanes,
    /// `display-message` reply pipelined atomically before `CapturePane` to snapshot `TmuxPaneModes`.
    PaneModes { session_id: SessionId },
    /// `capture-pane` replay targeting `session_id` (optionally prefixed with screen clear).
    /// A clearing replay drops parked output unparsed, since it carries the full history, and applies
    /// the preceding `PaneModes` snapshot (when present) to restore alt-screen, modes, and cursor.
    CapturePane {
        session_id: SessionId,
        clear_first: bool,
    },
    /// `send-keys -H` input chunk targeting `session_id`; `%error` logs and emits `SessionOutputEvent::Error`.
    SendKeys { session_id: SessionId },
    /// `new-window` response binding the returned pane id to `session_id`, then replaying its deferred commands.
    SpawnWindow {
        session_id: SessionId,
        size: TerminalSize,
        output_tx: SyncSender<Vec<u8>>,
    },
}

/// Staged hard-redraw timer for a `tmux` pane preventing `SIGWINCH` coalescing and premature `capture-pane`.
#[derive(Debug, Clone, Copy)]
enum PendingRedrawStage {
    /// Waiting to restore the pane's exact `TerminalSize` after the bounce resize took effect.
    RestoreSize { at: Instant },
    /// Waiting for the TUI to finish repainting at the restored size before issuing `capture-pane`.
    CapturePane { at: Instant },
}

/// A Session waiting on its `new-window` reply.
struct PendingSpawn {
    /// When the reply counts as stalled (`SPAWN_REPLY_DEADLINE`), `None` until written after handshake confirmation.
    deadline: Option<Instant>,
    /// Commands sent meanwhile, replayed in order once the pane binds. A close always queues past the cap, or the
    /// pane would outlive its tab.
    deferred: Vec<WorkerCommand>,
}

/// `new-window` spawn queued while a `Connecting` transport awaits its first wire frame (`handshake_confirmed`).
struct DeferredSpawn {
    session_id: SessionId,
    command: String,
    size: TerminalSize,
    output_tx: SyncSender<Vec<u8>>,
}

/// Per-Session remote `tmux` pane state owned by `RemoteWorker`.
struct BoundPane {
    pane_id: String,
    window_id: String,
    last_pane_info: TmuxPaneInfo,
    size: TerminalSize,
    adopted: bool,
    exited: bool,
    pending_capture_syncs: usize,
    pending_resync_modes: Option<TmuxPaneModes>,
    pending_redraw: Option<PendingRedrawStage>,
    needs_resync: bool,
    passthrough: TmuxPassthroughUnwrapper,
    output_tx: SyncSender<Vec<u8>>,
    /// Chunks waiting, in order, for room in `output_tx`.
    backlog: VecDeque<Vec<u8>>,
    backlog_bytes: usize,
    /// User input chunks queued in FIFO order while disconnected/reconnecting (capped at 64 KiB).
    pending_input: VecDeque<Vec<u8>>,
    pending_input_bytes: usize,
}

impl BoundPane {
    /// Moves backlogged chunks into `output_tx` in order until it is full; returns whether any were sent.
    fn flush_backlog(&mut self) -> bool {
        let mut sent = false;
        while let Some(bytes) = self.backlog.pop_front() {
            let len = bytes.len();
            match self.output_tx.try_send(bytes) {
                Ok(()) => {
                    self.backlog_bytes = self.backlog_bytes.saturating_sub(len);
                    sent = true;
                }
                Err(TrySendError::Full(bytes)) => {
                    self.backlog.push_front(bytes);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.backlog.clear();
                    self.backlog_bytes = 0;
                    break;
                }
            }
        }
        sent
    }
}

/// Active `tmux -C` transport connection and its FIFO queue of pending client commands.
struct ActiveConnection {
    generation: u64,
    handshake_confirmed: bool,
    stdin: Option<Box<dyn Write + Send>>,
    shutdown: Option<Box<dyn FnOnce() + Send>>,
    pending_commands: VecDeque<PendingCommand>,
}

impl ActiveConnection {
    /// Writes a raw control-mode command string to stdin and flushes immediately.
    fn write_raw(&mut self, command: &str) -> Result<(), CoreError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CoreError::backend("write tmux control stdin", "stdin closed"))?;
        stdin
            .write_all(command.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|err| CoreError::backend("write tmux control stdin", err.to_string()))
    }

    /// Writes a control-mode command and pushes its matching `PendingCommand` onto the FIFO response queue.
    fn write_command(&mut self, command: &str, pending: PendingCommand) -> Result<(), CoreError> {
        self.write_raw(command)?;
        self.pending_commands.push_back(pending);
        Ok(())
    }

    /// Writes one or more `send-keys -H` commands in a single `write_all`/`flush`, queuing one `PendingCommand::SendKeys` per command.
    fn write_send_keys_commands(
        &mut self,
        session_id: SessionId,
        commands: &[String],
    ) -> Result<(), CoreError> {
        match commands {
            [] => Ok(()),
            [single] => self.write_command(single, PendingCommand::SendKeys { session_id }),
            many => {
                let total_len = many
                    .iter()
                    .try_fold(0usize, |acc, cmd| acc.checked_add(cmd.len()))
                    .ok_or(CoreError::ArithmeticOverflow)?;
                let mut combined = String::with_capacity(total_len);
                for cmd in many {
                    combined.push_str(cmd);
                }
                self.write_raw(&combined)?;
                self.pending_commands.extend(
                    std::iter::repeat_with(|| PendingCommand::SendKeys { session_id })
                        .take(many.len()),
                );
                Ok(())
            }
        }
    }
}

impl Drop for ActiveConnection {
    fn drop(&mut self) {
        // Close stdin before invoking shutdown so the child sees EOF before grace-wait/kill.
        self.stdin.take();
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

/// Atomically reserves one command slot up to `cap` via CAS without risking integer overflow (`RULE-025`, `PROG-072`).
fn try_reserve_command_slot(counter: &AtomicUsize, cap: usize) -> Result<(), ()> {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < cap).then(|| current.checked_add(1)).flatten()
        })
        .map(|_| ())
        .map_err(|_| ())
}

/// Releases one previously reserved command slot without underflowing below zero (`RULE-025`).
fn release_command_slot(counter: &AtomicUsize) {
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        current.checked_sub(1)
    });
}

/// Remote SSH `SessionBackend` driving `tmux` Control Mode (`tmux -C`) over OpenSSH `ControlPersist`.
///
/// Adopts pre-existing remote `tmux` sessions, forwards raw OSC 7501 and `pane_dead_status`,
/// recovers automatically from dropped sockets / laptop sleep, and detaches cleanly on `Drop`.
pub struct RemoteTmuxSessionBackend {
    host_id: HostId,
    adopt_existing_sessions: bool,
    kill_adopted_on_close: bool,
    force_kill_sessions: HashSet<SessionId>,
    worker_tx: Sender<WorkerInput>,
    queued_commands: Arc<AtomicUsize>,
    output_rxs: BTreeMap<SessionId, Receiver<Vec<u8>>>,
    bg_poll_cursor: usize,
    /// Keystroke-to-first-output estimators, stamped in `write_input` and closed in `poll_events_prioritized`; local tmux panes fill them too but only remote ones are read.
    echo_latency: HashMap<SessionId, EchoLatencyEstimator>,
    lifecycle_rx: Receiver<SessionOutputEvent>,
    discovered_rx: Receiver<DiscoveredRemotePane>,
    known_sessions: Arc<Mutex<HashSet<SessionId>>>,
    session_runtime_metadata: Arc<Mutex<HashMap<SessionId, PaneRuntimeMetadata>>>,
    session_pane_ids: Arc<Mutex<HashMap<SessionId, String>>>,
    session_pane_infos: Arc<Mutex<HashMap<SessionId, (DiscoveredRemotePane, bool)>>>,
    unattached_live_panes: Arc<Mutex<Vec<DiscoveredRemotePane>>>,
    unattached_dirty: Arc<AtomicBool>,
    initial_list_synced: Arc<AtomicBool>,
    metadata_dirty: Arc<AtomicBool>,
    host_is_active: Arc<AtomicBool>,
    wakeup_signal: Option<WakeupSignal>,
    status: Arc<Mutex<RemoteConnectionStatus>>,
    shutdown_flag: Arc<AtomicBool>,
    worker_exited: Arc<AtomicBool>,
    force_shutdown: SharedShutdownHook,
    /// Live PID of the isolated local `tmux -L <socket>` server when backed by `LocalTmuxTransport`.
    local_server_pid: Option<Arc<AtomicU32>>,
    worker_handle: Option<JoinHandle<()>>,
}

/// Builds a synthetic `RemoteHostConfig` carrier representing an isolated local persistent `tmux` Host (`RULE-027`).
fn build_local_tmux_carrier(local_config: &LocalHostConfig) -> Result<RemoteHostConfig, CoreError> {
    local_config.validate().map_err(CoreError::from)?;
    let mut carrier =
        RemoteHostConfig::new(local_config.id.clone(), local_config.label.clone(), "local")
            .map_err(CoreError::from)?;
    carrier.tmux_socket = Some(local_config.tmux_socket.clone());
    carrier.tmux_session = local_config.tmux_session.clone();
    carrier.adopt_existing_sessions = true;
    Ok(carrier)
}

impl RemoteTmuxSessionBackend {
    /// Creates a remote `tmux` backend connected over OpenSSH `ControlMaster`/`ControlPersist`.
    pub fn new(host_config: RemoteHostConfig) -> Result<Self, CoreError> {
        Self::new_inner(host_config, None)
    }

    /// Creates a remote `tmux` backend wired to an event-driven `WakeupSignal`.
    pub fn new_with_wakeup(
        host_config: RemoteHostConfig,
        wakeup_signal: WakeupSignal,
    ) -> Result<Self, CoreError> {
        Self::new_inner(host_config, Some(wakeup_signal))
    }

    /// Validates `host_config`, constructs the SSH transport, and launches the remote `tmux` worker.
    fn new_inner(
        host_config: RemoteHostConfig,
        wakeup_signal: Option<WakeupSignal>,
    ) -> Result<Self, CoreError> {
        host_config.validate().map_err(CoreError::from)?;
        let transport = SshTmuxTransport::new(host_config.clone());
        Self::with_transport_options_and_wakeup(
            host_config,
            transport,
            DEFAULT_RECONNECT_INITIAL_BACKOFF,
            DEFAULT_PANE_LIVENESS_POLL_INTERVAL,
            RemoteTmuxOptions::default(),
            wakeup_signal,
        )
    }

    /// Creates a dedicated persistent local `tmux -C` backend (`owo-mux-local`, zero SSH).
    pub fn new_local(local_config: &LocalHostConfig) -> Result<Self, CoreError> {
        Self::new_local_inner(local_config, None, true, default_scrubbed_env_vars())
    }

    /// Creates a dedicated persistent local `tmux -C` backend wired to `wakeup_signal`, deferring
    /// new session creation when `bootstrap_if_missing` is `false` and no local session exists yet.
    pub fn new_local_with_wakeup_and_bootstrap(
        local_config: &LocalHostConfig,
        wakeup_signal: WakeupSignal,
        bootstrap_if_missing: bool,
    ) -> Result<Self, CoreError> {
        Self::new_local_inner(
            local_config,
            Some(wakeup_signal),
            bootstrap_if_missing,
            default_scrubbed_env_vars(),
        )
    }

    /// Probes local `tmux >= 3.2`, connects the isolated local server, and launches the local `tmux` worker.
    fn new_local_inner(
        local_config: &LocalHostConfig,
        wakeup_signal: Option<WakeupSignal>,
        bootstrap_if_missing: bool,
        scrubbed_env_vars: Vec<String>,
    ) -> Result<Self, CoreError> {
        let carrier = build_local_tmux_carrier(local_config)?;
        let (transport, connected_to_session) =
            LocalTmuxTransport::probe_and_connect_with_bootstrap_and_scrub_env(
                &local_config.tmux_socket,
                &local_config.tmux_session,
                bootstrap_if_missing,
                scrubbed_env_vars,
            )?;
        let local_server_pid = transport.server_pid_handle();
        let mut backend = Self::with_transport_options_wakeup_and_idle(
            carrier,
            transport,
            DEFAULT_RECONNECT_INITIAL_BACKOFF,
            DEFAULT_PANE_LIVENESS_POLL_INTERVAL,
            RemoteTmuxOptions::local_persistent(),
            wakeup_signal,
            !connected_to_session,
        )?;
        backend.local_server_pid = Some(local_server_pid);
        Ok(backend)
    }

    /// Creates a dedicated persistent local `tmux` backend with an injected `TmuxTransport` seam (`PROG-039`).
    pub fn with_local_transport<T: TmuxTransport>(
        local_config: &LocalHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
    ) -> Result<Self, CoreError> {
        let carrier = build_local_tmux_carrier(local_config)?;
        Self::with_transport_options_and_wakeup(
            carrier,
            transport,
            initial_reconnect_backoff,
            liveness_poll_interval,
            RemoteTmuxOptions::local_persistent(),
            None,
        )
    }

    /// Creates a remote `tmux` backend with an injected `TmuxTransport` seam (`PROG-039`, `PROG-043`).
    pub fn with_transport<T: TmuxTransport>(
        host_config: RemoteHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
    ) -> Result<Self, CoreError> {
        Self::with_transport_options_and_wakeup(
            host_config,
            transport,
            initial_reconnect_backoff,
            liveness_poll_interval,
            RemoteTmuxOptions::default(),
            None,
        )
    }

    /// Creates a `tmux -C` backend with an injected `TmuxTransport` seam and explicit close/server `options`.
    pub fn with_transport_and_options<T: TmuxTransport>(
        host_config: RemoteHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
        options: RemoteTmuxOptions,
    ) -> Result<Self, CoreError> {
        Self::with_transport_options_and_wakeup(
            host_config,
            transport,
            initial_reconnect_backoff,
            liveness_poll_interval,
            options,
            None,
        )
    }

    /// Creates a `tmux -C` backend with an injected `TmuxTransport` seam, explicit `options`, and optional `wakeup_signal`.
    pub fn with_transport_options_and_wakeup<T: TmuxTransport>(
        host_config: RemoteHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
        options: RemoteTmuxOptions,
        wakeup_signal: Option<WakeupSignal>,
    ) -> Result<Self, CoreError> {
        Self::with_transport_options_wakeup_and_idle(
            host_config,
            transport,
            initial_reconnect_backoff,
            liveness_poll_interval,
            options,
            wakeup_signal,
            false,
        )
    }

    /// Shared constructor wiring `RemoteWorker` with optional initial `idle_empty` state (`RULE-027`).
    fn with_transport_options_wakeup_and_idle<T: TmuxTransport>(
        host_config: RemoteHostConfig,
        transport: T,
        initial_reconnect_backoff: Duration,
        liveness_poll_interval: Duration,
        options: RemoteTmuxOptions,
        wakeup_signal: Option<WakeupSignal>,
        start_idle_empty: bool,
    ) -> Result<Self, CoreError> {
        host_config.validate().map_err(CoreError::from)?;

        let clamped_backoff = initial_reconnect_backoff.min(MAX_RECONNECT_BACKOFF);
        let (worker_tx, worker_rx) = mpsc::channel::<WorkerInput>();
        let queued_commands = Arc::new(AtomicUsize::new(0));
        let (lifecycle_tx, lifecycle_rx) = mpsc::channel::<SessionOutputEvent>();
        let (discovered_tx, discovered_rx) =
            mpsc::sync_channel::<DiscoveredRemotePane>(MAX_QUEUED_DISCOVERED_PANES);
        let known_sessions = Arc::new(Mutex::new(HashSet::new()));
        let session_runtime_metadata = Arc::new(Mutex::new(HashMap::new()));
        let session_pane_ids = Arc::new(Mutex::new(HashMap::new()));
        let session_pane_infos = Arc::new(Mutex::new(HashMap::new()));
        let unattached_live_panes = Arc::new(Mutex::new(Vec::new()));
        let unattached_dirty = Arc::new(AtomicBool::new(false));
        let initial_list_synced = Arc::new(AtomicBool::new(start_idle_empty));
        let metadata_dirty = Arc::new(AtomicBool::new(false));
        let host_is_active = Arc::new(AtomicBool::new(true));
        let worker_wakeup = wakeup_signal.clone();
        let initial_status = if start_idle_empty {
            RemoteConnectionStatus::Disconnected
        } else {
            RemoteConnectionStatus::Connecting
        };
        let status = Arc::new(Mutex::new(initial_status));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_exited = Arc::new(AtomicBool::new(false));
        let force_shutdown: SharedShutdownHook = Arc::new(Mutex::new(None));

        let adopt_existing_sessions = host_config.adopt_existing_sessions;
        let kill_adopted_on_close = options.kill_adopted_on_close;
        let worker_state = RemoteWorker {
            host_config: host_config.clone(),
            options,
            wakeup_signal: worker_wakeup,
            transport,
            worker_tx: worker_tx.clone(),
            worker_rx,
            queued_commands: Arc::clone(&queued_commands),
            lifecycle_tx,
            discovered_tx,
            known_sessions: Arc::clone(&known_sessions),
            session_runtime_metadata: Arc::clone(&session_runtime_metadata),
            session_pane_ids: Arc::clone(&session_pane_ids),
            session_pane_infos: Arc::clone(&session_pane_infos),
            unattached_live_panes: Arc::clone(&unattached_live_panes),
            unattached_dirty: Arc::clone(&unattached_dirty),
            initial_list_synced: Arc::clone(&initial_list_synced),
            metadata_dirty: Arc::clone(&metadata_dirty),
            host_is_active: Arc::clone(&host_is_active),
            status: Arc::clone(&status),
            shutdown_flag: Arc::clone(&shutdown_flag),
            worker_exited: Arc::clone(&worker_exited),
            force_shutdown: Arc::clone(&force_shutdown),
            initial_reconnect_backoff: clamped_backoff,
            liveness_backoff: AdaptiveLivenessPollBackoff::new(liveness_poll_interval),
            generation: 0,
            connection: None,
            pending_reconnect_reason: None,
            reconnect_attempt: 0,
            current_backoff: clamped_backoff,
            flow: TmuxFlowController::new(),
            sessions_by_id: HashMap::new(),
            spawning: HashMap::new(),
            deferred_spawns: VecDeque::new(),
            session_by_pane: HashMap::new(),
            announced_panes: HashSet::new(),
            closed_panes: HashSet::new(),
            idle_empty: start_idle_empty,
            kill_bootstrap_pane_on_next_list: false,
            pending_liveness_refresh: false,
            last_liveness_poll: Instant::now(),
        };

        let host_id = host_config.id.clone();
        let worker_handle = thread::Builder::new()
            .name(format!("owo-mux-tmux-{host_id}"))
            .spawn(move || worker_state.run())
            .map_err(|err| CoreError::backend("spawn remote tmux worker", err.to_string()))?;

        Ok(Self {
            host_id,
            adopt_existing_sessions,
            kill_adopted_on_close,
            force_kill_sessions: HashSet::new(),
            worker_tx,
            queued_commands,
            output_rxs: BTreeMap::new(),
            bg_poll_cursor: 0,
            echo_latency: HashMap::new(),
            lifecycle_rx,
            discovered_rx,
            known_sessions,
            session_runtime_metadata,
            session_pane_ids,
            session_pane_infos,
            unattached_live_panes,
            unattached_dirty,
            initial_list_synced,
            metadata_dirty,
            host_is_active,
            wakeup_signal,
            status,
            shutdown_flag,
            worker_exited,
            force_shutdown,
            local_server_pid: None,
            worker_handle: Some(worker_handle),
        })
    }

    /// Initiates FIFO worker shutdown (draining prior `CloseSession` commands before detaching).
    pub(crate) fn begin_shutdown(&self) {
        if self.worker_handle.is_none() {
            return;
        }
        let _ = self.worker_tx.send(WorkerInput::Shutdown);
    }

    /// Waits for clean worker exit after `begin_shutdown`, forcing transport teardown only if wedged, and joins the worker thread.
    pub(crate) fn finish_shutdown(&mut self) {
        if self.worker_handle.is_none() {
            return;
        }
        let fifo_deadline = Instant::now().checked_add(WORKER_FIFO_SHUTDOWN_SLICE);
        while !self.worker_exited.load(Ordering::Acquire)
            && fifo_deadline.is_some_and(|limit| Instant::now() < limit)
        {
            thread::sleep(WORKER_SHUTDOWN_POLL_SLICE);
        }
        self.shutdown_flag.store(true, Ordering::SeqCst);
        let _ = self.worker_tx.send(WorkerInput::Shutdown);
        let remaining_grace =
            WORKER_SHUTDOWN_GRACE_PERIOD.saturating_sub(WORKER_FIFO_SHUTDOWN_SLICE);
        let deadline = Instant::now().checked_add(remaining_grace);
        while !self.worker_exited.load(Ordering::Acquire)
            && deadline.is_some_and(|limit| Instant::now() < limit)
        {
            thread::sleep(WORKER_SHUTDOWN_POLL_SLICE);
        }
        if !self.worker_exited.load(Ordering::Acquire)
            && let Ok(mut guard) = self.force_shutdown.lock()
            && let Some(shutdown) = guard.take()
        {
            shutdown();
        }
        if let Some(handle) = self.worker_handle.take()
            && handle.join().is_err()
        {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "remote_tmux",
                None,
                None,
                &format!(
                    "owo-mux tmux worker ({}) panicked on shutdown",
                    self.host_id
                ),
            );
        }
    }

    /// Idempotently detaches the `tmux -C` control client cleanly and joins the worker thread so sessions survive app exit.
    pub fn shutdown(&mut self) {
        self.begin_shutdown();
        self.finish_shutdown();
    }

    /// Returns the current connection / reconnect status of the remote SSH transport.
    pub fn connection_status(&self) -> RemoteConnectionStatus {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(RemoteConnectionStatus::Disconnected)
    }

    /// Drains newly discovered `tmux` panes awaiting adoption into the Sidebar.
    pub fn drain_discovered_panes(&mut self) -> Vec<DiscoveredRemotePane> {
        let mut panes = Vec::new();
        while let Ok(pane) = self.discovered_rx.try_recv() {
            panes.push(pane);
        }
        panes
    }

    /// Returns `true` once this Host has completed at least one `list-panes` reconciliation pass.
    pub fn has_completed_initial_sync(&self) -> bool {
        self.initial_list_synced.load(Ordering::Acquire)
    }

    /// Returns `true` when this Host is configured to discover and adopt pre-existing `tmux` panes.
    pub fn adopts_existing_sessions(&self) -> bool {
        self.adopt_existing_sessions
    }

    /// Returns the latest `DiscoveredRemotePane` snapshot and `adopted` flag for `session_id`, if bound.
    pub fn session_pane_info(&self, session_id: SessionId) -> Option<(DiscoveredRemotePane, bool)> {
        self.session_pane_infos
            .lock()
            .ok()
            .and_then(|guard| guard.get(&session_id).cloned())
    }

    /// Returns the rolling keystroke-to-first-output latency for `session_id`, or `None` before its first sample.
    pub fn echo_latency(&self, session_id: SessionId) -> Option<EchoLatencySummary> {
        self.echo_latency.get(&session_id)?.summary()
    }

    /// Returns all currently live, unattached `tmux` panes last observed on this Host.
    pub fn unattached_live_panes(&self) -> Vec<DiscoveredRemotePane> {
        self.unattached_live_panes
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Returns a live snapshot callback yielding the isolated local `tmux` server PID plus every
    /// known local `tmux` pane PID (attached and unattached).
    ///
    /// Returns `None` if either internal lock is poisoned so callers fail closed (`ControlPeerOrigin::Unverified`).
    pub fn active_pane_pids_provider(&self) -> PtyPidProvider {
        let session_pane_infos = Arc::clone(&self.session_pane_infos);
        let unattached_live_panes = Arc::clone(&self.unattached_live_panes);
        let local_server_pid = self.local_server_pid.clone();
        Arc::new(move || {
            let infos = session_pane_infos.lock().ok()?;
            let unattached = unattached_live_panes.lock().ok()?;
            let mut pids = HashSet::new();
            if let Some(server_pid) = &local_server_pid {
                let raw = server_pid.load(Ordering::Acquire);
                if raw > 0 {
                    pids.insert(raw);
                }
            }
            for (discovered, _) in infos.values() {
                if let Some(pid) = discovered.pane.pane_pid
                    && pid > 0
                {
                    pids.insert(pid);
                }
            }
            for discovered in unattached.iter() {
                if let Some(pid) = discovered.pane.pane_pid
                    && pid > 0
                {
                    pids.insert(pid);
                }
            }
            Some(pids)
        })
    }

    /// Returns a live snapshot callback yielding the isolated local `tmux` server PID, every known
    /// local `tmux` pane PID, and the `pane_pid -> SessionId` ownership map for attached Sessions.
    pub fn active_pane_sessions_provider(&self) -> PtySessionPidProvider {
        let session_pane_infos = Arc::clone(&self.session_pane_infos);
        let unattached_live_panes = Arc::clone(&self.unattached_live_panes);
        let local_server_pid = self.local_server_pid.clone();
        Arc::new(move || {
            let infos = session_pane_infos.lock().ok()?;
            let unattached = unattached_live_panes.lock().ok()?;
            let mut snapshot = ActivePtyPidSnapshot::default();
            if let Some(server_pid) = &local_server_pid {
                let raw = server_pid.load(Ordering::Acquire);
                if raw > 0 {
                    snapshot.root_pids.insert(raw);
                }
            }
            for (&session_id, (discovered, _)) in infos.iter() {
                if let Some(pid) = discovered.pane.pane_pid
                    && pid > 0
                {
                    snapshot.root_pids.insert(pid);
                    snapshot.session_by_root_pid.insert(pid, session_id);
                }
            }
            for discovered in unattached.iter() {
                if let Some(pid) = discovered.pane.pane_pid
                    && pid > 0
                {
                    snapshot.root_pids.insert(pid);
                }
            }
            Some(snapshot)
        })
    }

    /// Returns `true` if `unattached_live_panes` changed since the last check and clears the flag.
    pub fn take_unattached_dirty(&self) -> bool {
        self.unattached_dirty.swap(false, Ordering::AcqRel)
    }

    /// Returns the `tmux` pane identifier (for example `%3`) bound to `session_id`, if any.
    pub fn session_tmux_pane_id(&self, session_id: SessionId) -> Option<String> {
        self.session_pane_ids
            .lock()
            .ok()
            .and_then(|guard| guard.get(&session_id).cloned())
    }

    /// Binds a `SessionId` to a discovered local or remote `tmux` pane and triggers resize + scrollback replay.
    pub fn adopt_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        validate_pane_id(&discovered.pane.pane_id).map_err(CoreError::from)?;
        validate_window_id(&discovered.pane.window_id).map_err(CoreError::from)?;
        {
            let mut sessions = self.known_sessions.lock().map_err(|_| {
                CoreError::backend("adopt remote pane", "session registry poisoned")
            })?;
            if sessions.contains(&session_id) {
                return Err(CoreError::DuplicateSession(session_id));
            }
            let mut pane_ids = self.session_pane_ids.lock().map_err(|_| {
                CoreError::backend("adopt remote pane", "pane id registry poisoned")
            })?;
            sessions.insert(session_id);
            pane_ids.insert(session_id, discovered.pane.pane_id.clone());
        }
        if let Ok(mut map) = self.session_runtime_metadata.lock() {
            map.insert(
                session_id,
                runtime_metadata_from_pane(&discovered.pane, None),
            );
        }
        if let Ok(mut infos) = self.session_pane_infos.lock() {
            infos.insert(session_id, (discovered.clone(), true));
        }
        self.metadata_dirty.store(true, Ordering::Release);
        let (output_tx, output_rx) =
            mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_REMOTE_CHUNKS_PER_SESSION);
        self.output_rxs.insert(session_id, output_rx);
        if let Err(err) = self.enqueue_command(
            "adopt remote pane",
            WorkerCommand::AdoptPane {
                session_id,
                pane: discovered.pane.clone(),
                size,
                output_tx,
            },
        ) {
            self.output_rxs.remove(&session_id);
            if let Ok(mut sessions) = self.known_sessions.lock() {
                sessions.remove(&session_id);
            }
            if let Ok(mut pane_ids) = self.session_pane_ids.lock() {
                pane_ids.remove(&session_id);
            }
            if let Ok(mut infos) = self.session_pane_infos.lock() {
                infos.remove(&session_id);
            }
            if let Ok(mut map) = self.session_runtime_metadata.lock() {
                map.remove(&session_id);
            }
            return Err(err);
        }
        if let Ok(mut unattached) = self.unattached_live_panes.lock() {
            let before_len = unattached.len();
            unattached.retain(|entry| entry.pane.pane_id != discovered.pane.pane_id);
            if unattached.len() != before_len {
                self.unattached_dirty.store(true, Ordering::Release);
            }
        }
        Ok(())
    }

    /// Triggers the optional wakeup signal when additional queued `tmux` output remains.
    fn signal_wakeup(&self) {
        if let Some(signal) = &self.wakeup_signal {
            signal.signal();
        }
    }

    /// Drains and coalesces up to `max_chunks` or about `max_bytes` (overshooting by at most one chunk) from one `tmux` pane receiver.
    ///
    /// Returns `(drained_chunks, drained_bytes, hit_cap)`; `hit_cap` means chunks may remain queued.
    fn drain_remote_channel(
        session_id: SessionId,
        rx: &Receiver<Vec<u8>>,
        max_chunks: usize,
        max_bytes: usize,
        out_events: &mut Vec<SessionOutputEvent>,
    ) -> (usize, usize, bool) {
        let mut drained = 0usize;
        let mut drained_bytes = 0usize;
        let mut coalesced: Option<Vec<u8>> = None;
        let mut hit_cap = false;

        while drained < max_chunks {
            match rx.try_recv() {
                Ok(bytes) => {
                    drained += 1;
                    drained_bytes += bytes.len();
                    match &mut coalesced {
                        Some(buf) => buf.extend_from_slice(&bytes),
                        None => coalesced = Some(bytes),
                    }
                    if drained_bytes >= max_bytes {
                        hit_cap = true;
                        break;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if drained >= max_chunks {
            hit_cap = true;
        }

        if let Some(bytes) = coalesced {
            out_events.push(SessionOutputEvent::Output { session_id, bytes });
        }
        (drained, drained_bytes, hit_cap)
    }

    fn enqueue_command(&self, context: &str, command: WorkerCommand) -> Result<(), CoreError> {
        if try_reserve_command_slot(&self.queued_commands, MAX_QUEUED_WORKER_COMMANDS).is_err() {
            return Err(CoreError::backend(
                context,
                format!(
                    "remote host {} command queue is full (cap {MAX_QUEUED_WORKER_COMMANDS})",
                    self.host_id
                ),
            ));
        }
        if self
            .worker_tx
            .send(WorkerInput::Command(Box::new(command)))
            .is_err()
        {
            release_command_slot(&self.queued_commands);
            return Err(CoreError::backend(
                context,
                format!("remote host {} worker stopped", self.host_id),
            ));
        }
        Ok(())
    }

    fn require_known_session(&self, session_id: SessionId) -> Result<(), CoreError> {
        let sessions = self
            .known_sessions
            .lock()
            .map_err(|_| CoreError::backend("remote tmux", "session registry poisoned"))?;
        if sessions.contains(&session_id) {
            Ok(())
        } else {
            Err(CoreError::UnknownSession(session_id))
        }
    }
}

impl SessionBackend for RemoteTmuxSessionBackend {
    /// Registers the Session and returns without waiting for `new-window`; a failed spawn arrives later as
    /// `SessionOutputEvent::Error`, and input sent before the pane binds is replayed once it does.
    ///
    /// Spawns while `Connecting`, `Disconnected`, or `Reconnecting` are forwarded to the worker, which wakes or
    /// reconnects immediately and defers `new-window` until the `tmux -C` handshake confirms.
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        let session_id = config.session_id;
        {
            let mut sessions = self.known_sessions.lock().map_err(|_| {
                CoreError::backend("spawn remote tmux session", "session registry poisoned")
            })?;
            if !sessions.insert(session_id) {
                return Err(CoreError::DuplicateSession(session_id));
            }
        }

        self.host_is_active.store(true, Ordering::Relaxed);
        let (output_tx, output_rx) =
            mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_REMOTE_CHUNKS_PER_SESSION);
        if let Err(err) = self.enqueue_command(
            "spawn remote tmux session",
            WorkerCommand::SpawnSession { config, output_tx },
        ) {
            if let Ok(mut sessions) = self.known_sessions.lock() {
                sessions.remove(&session_id);
            }
            return Err(err);
        }
        self.output_rxs.insert(session_id, output_rx);
        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        self.require_known_session(session_id)?;
        self.host_is_active.store(true, Ordering::Relaxed);
        self.enqueue_command(
            "write remote tmux input",
            WorkerCommand::WriteInput {
                session_id,
                bytes: bytes.to_vec(),
            },
        )?;
        if is_echo_probe_input(bytes)
            && self.connection_status() == RemoteConnectionStatus::Connected
        {
            self.echo_latency
                .entry(session_id)
                .or_default()
                .record_input(Instant::now());
        }
        Ok(())
    }

    fn write_terminal_reply(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        if bytes == OSC_7501_CAPABILITY_RESPONSE {
            self.write_input(session_id, bytes)
        } else {
            Ok(())
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        self.require_known_session(session_id)?;
        self.host_is_active.store(true, Ordering::Relaxed);
        self.enqueue_command(
            "resize remote tmux session",
            WorkerCommand::ResizeSession { session_id, size },
        )
    }

    fn force_redraw_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        self.require_known_session(session_id)?;
        self.enqueue_command(
            "force redraw remote tmux session",
            WorkerCommand::ForceRedrawSession { session_id, size },
        )
    }

    fn refresh_metadata(&mut self) {
        if let Err(err) = self.enqueue_command(
            "refresh remote tmux metadata",
            WorkerCommand::RefreshMetadata,
        ) {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "remote_tmux",
                None,
                None,
                &format!(
                    "owo-mux remote tmux ({}) metadata refresh enqueue failed: {err}",
                    self.host_id
                ),
            );
        }
    }

    fn mark_force_kill_on_close(&mut self, session_id: SessionId) {
        self.force_kill_sessions.insert(session_id);
    }

    /// Drops the output receiver and echo estimator first, since a failed spawn already forgot the Session, then closes
    /// it on the worker.
    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let force_kill = self.force_kill_sessions.remove(&session_id);
        self.output_rxs.remove(&session_id);
        self.echo_latency.remove(&session_id);
        self.require_known_session(session_id)?;
        self.enqueue_command(
            "close remote tmux session",
            WorkerCommand::CloseSession {
                session_id,
                force_kill,
            },
        )?;
        if let Ok(mut sessions) = self.known_sessions.lock() {
            sessions.remove(&session_id);
        }
        if let Ok(mut metadata) = self.session_runtime_metadata.lock() {
            metadata.remove(&session_id);
        }
        if let Ok(mut pane_ids) = self.session_pane_ids.lock() {
            pane_ids.remove(&session_id);
        }
        let closed_info = self
            .session_pane_infos
            .lock()
            .ok()
            .and_then(|mut infos| infos.remove(&session_id));
        if let Some((pane_info, adopted)) = closed_info
            && adopted
            && !force_kill
            && !self.kill_adopted_on_close
            && !pane_info.pane.is_dead
            && let Ok(mut unattached) = self.unattached_live_panes.lock()
            && upsert_discovered_pane(&mut unattached, pane_info)
        {
            self.unattached_dirty.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized(None)
    }

    /// Drains the active pane first, then background panes round-robin; a one-chunk byte floor keeps them draining while the active one floods.
    fn poll_events_prioritized(
        &mut self,
        active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized_with_secondary(active_session, None)
    }

    /// Drains the active pane (and optional secondary prioritized pane, such as a visible docked
    /// OwO Helper running in persistent local `tmux -C`) first on foreground QoS, then background
    /// panes round-robin; a one-chunk byte floor keeps each tier draining while another pane floods.
    fn poll_events_prioritized_with_secondary(
        &mut self,
        active_session: Option<SessionId>,
        secondary_active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        let secondary_session = secondary_active_session.filter(|id| Some(*id) != active_session);
        let owns_active = active_session.is_some_and(|id| self.output_rxs.contains_key(&id));
        let owns_secondary = secondary_session.is_some_and(|id| self.output_rxs.contains_key(&id));
        self.host_is_active
            .store(owns_active || owns_secondary, Ordering::Relaxed);

        let mut events = Vec::new();
        let mut hit_any_cap = false;
        let mut prioritized_bytes = 0usize;

        for prioritized_id in [active_session, secondary_session].into_iter().flatten() {
            if let Some(rx) = self.output_rxs.get(&prioritized_id) {
                // Clamp remaining foreground budget to at least one worker chunk so a flooding active pane never starves Helper.
                let byte_budget = MAX_REMOTE_OUTPUT_BYTES_PER_POLL
                    .saturating_sub(prioritized_bytes)
                    .max(MAX_COALESCED_WORKER_OUTPUT_BYTES);
                let (_, drained_bytes, capped) = Self::drain_remote_channel(
                    prioritized_id,
                    rx,
                    MAX_ACTIVE_REMOTE_CHUNKS_PER_POLL,
                    byte_budget,
                    &mut events,
                );
                // Saturate accumulated foreground byte count so per-poll accounting never wraps.
                prioritized_bytes = prioritized_bytes.saturating_add(drained_bytes);
                hit_any_cap |= capped;
            }
        }

        let prioritized_count = usize::from(owns_active) + usize::from(owns_secondary);
        // Clamp background pane count to zero if prioritized IDs ever exceed map size.
        let bg_count = self.output_rxs.len().saturating_sub(prioritized_count);
        if let Some(per_session_raw) = MAX_BACKGROUND_REMOTE_CHUNKS_PER_POLL.checked_div(bg_count) {
            let start = self.bg_poll_cursor % bg_count;
            self.bg_poll_cursor = self.bg_poll_cursor.wrapping_add(1);
            let mut remaining = MAX_BACKGROUND_REMOTE_CHUNKS_PER_POLL;
            let per_session_budget = per_session_raw.max(1);
            let mut remaining_bytes = MAX_REMOTE_OUTPUT_BYTES_PER_POLL
                .saturating_sub(prioritized_bytes)
                .max(MAX_COALESCED_WORKER_OUTPUT_BYTES);

            let bg_iter = self
                .output_rxs
                .iter()
                .filter(|&(&id, _)| Some(id) != active_session && Some(id) != secondary_session);
            for (&session_id, rx) in bg_iter.clone().skip(start).chain(bg_iter.take(start)) {
                if remaining == 0 || remaining_bytes == 0 {
                    hit_any_cap = true;
                    break;
                }
                let budget = remaining.min(per_session_budget);
                let (drained, drained_bytes, capped) = Self::drain_remote_channel(
                    session_id,
                    rx,
                    budget,
                    remaining_bytes,
                    &mut events,
                );
                remaining = remaining.saturating_sub(drained);
                remaining_bytes = remaining_bytes.saturating_sub(drained_bytes);
                hit_any_cap |= capped;
            }
        }

        if !self.echo_latency.is_empty() {
            let now = Instant::now();
            for event in &events {
                // shortcut: any output closes the sample, so an agent streaming right after a keystroke reads as a fast echo; upgrade by matching echoed bytes if #410 needs it.
                if let SessionOutputEvent::Output { session_id, .. } = event
                    && let Some(echo) = self.echo_latency.get_mut(session_id)
                {
                    echo.record_output(now);
                }
            }
        }

        while let Ok(event) = self.lifecycle_rx.try_recv() {
            events.push(event);
        }

        if hit_any_cap {
            self.signal_wakeup();
        }
        events
    }

    fn tracks_metadata_dirty(&self) -> bool {
        true
    }

    fn take_metadata_dirty(&mut self) -> bool {
        self.metadata_dirty.swap(false, Ordering::AcqRel)
    }

    fn session_metadata_snapshot(&self, session_id: SessionId) -> SessionMetadataSnapshot {
        self.session_runtime_metadata
            .lock()
            .ok()
            .and_then(|guard| {
                guard.get(&session_id).map(|meta| SessionMetadataSnapshot {
                    liveness: meta.liveness,
                    working_directory: meta.working_directory.clone(),
                    foreground_command: meta.foreground_command.clone(),
                    pane_title: meta.pane_title.clone(),
                })
            })
            .unwrap_or_default()
    }

    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        self.session_runtime_metadata
            .lock()
            .ok()
            .and_then(|guard| guard.get(&session_id).and_then(|meta| meta.liveness))
    }

    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        self.session_runtime_metadata.lock().ok().and_then(|guard| {
            guard
                .get(&session_id)
                .and_then(|meta| meta.working_directory.clone())
        })
    }

    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        self.session_runtime_metadata.lock().ok().and_then(|guard| {
            guard
                .get(&session_id)
                .and_then(|meta| meta.foreground_command.clone())
        })
    }

    fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
        self.session_runtime_metadata.lock().ok().and_then(|guard| {
            guard
                .get(&session_id)
                .and_then(|meta| meta.pane_title.clone())
        })
    }
}

impl Drop for RemoteTmuxSessionBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Background state machine driving one remote `tmux -C` connection, reconnect backoff, pane discovery, and I/O routing.
struct RemoteWorker<T: TmuxTransport> {
    host_config: RemoteHostConfig,
    options: RemoteTmuxOptions,
    wakeup_signal: Option<WakeupSignal>,
    transport: T,
    worker_tx: Sender<WorkerInput>,
    worker_rx: Receiver<WorkerInput>,
    queued_commands: Arc<AtomicUsize>,
    lifecycle_tx: Sender<SessionOutputEvent>,
    discovered_tx: SyncSender<DiscoveredRemotePane>,
    known_sessions: Arc<Mutex<HashSet<SessionId>>>,
    session_runtime_metadata: Arc<Mutex<HashMap<SessionId, PaneRuntimeMetadata>>>,
    session_pane_ids: Arc<Mutex<HashMap<SessionId, String>>>,
    session_pane_infos: Arc<Mutex<HashMap<SessionId, (DiscoveredRemotePane, bool)>>>,
    unattached_live_panes: Arc<Mutex<Vec<DiscoveredRemotePane>>>,
    unattached_dirty: Arc<AtomicBool>,
    initial_list_synced: Arc<AtomicBool>,
    metadata_dirty: Arc<AtomicBool>,
    host_is_active: Arc<AtomicBool>,
    status: Arc<Mutex<RemoteConnectionStatus>>,
    shutdown_flag: Arc<AtomicBool>,
    worker_exited: Arc<AtomicBool>,
    force_shutdown: SharedShutdownHook,
    initial_reconnect_backoff: Duration,
    liveness_backoff: AdaptiveLivenessPollBackoff,
    generation: u64,
    connection: Option<ActiveConnection>,
    pending_reconnect_reason: Option<String>,
    reconnect_attempt: u32,
    current_backoff: Duration,
    flow: TmuxFlowController,
    sessions_by_id: HashMap<SessionId, BoundPane>,
    /// Sessions whose `new-window` reply is still in flight or queued for handshake.
    spawning: HashMap<SessionId, PendingSpawn>,
    /// Unsent `new-window` spawns queued while `!handshake_confirmed`, preserved across transient disconnects.
    deferred_spawns: VecDeque<DeferredSpawn>,
    session_by_pane: HashMap<String, SessionId>,
    announced_panes: HashSet<String>,
    closed_panes: HashSet<String>,
    idle_empty: bool,
    kill_bootstrap_pane_on_next_list: bool,
    /// Set when topology events arrive while a `list-panes -s` is already in flight so one follow-up runs on completion.
    pending_liveness_refresh: bool,
    last_liveness_poll: Instant,
}

impl<T: TmuxTransport> RemoteWorker<T> {
    /// Synchronizes this worker thread's P/E-core QoS class with whether its Host owns the active Session.
    fn sync_worker_qos(&self, current_active: &mut bool) {
        let desired = self.host_is_active.load(Ordering::Relaxed);
        sync_thread_qos_for_active(desired, current_active);
    }

    /// Triggers the optional coalescing wakeup signal so the UI drains new output, discovery, or metadata.
    fn signal_wakeup(&self) {
        if let Some(signal) = &self.wakeup_signal {
            signal.signal();
        }
    }

    /// Releases one reserved command queue slot whenever `input` carries a `WorkerCommand`.
    fn account_received_input(&self, input: &WorkerInput) {
        if matches!(input, WorkerInput::Command(_)) {
            release_command_slot(&self.queued_commands);
        }
    }

    /// Blocks for the next `WorkerInput` and releases its command slot if it carried a `WorkerCommand`.
    fn recv_worker_input(&self) -> Result<WorkerInput, mpsc::RecvError> {
        let input = self.worker_rx.recv()?;
        self.account_received_input(&input);
        Ok(input)
    }

    /// Waits up to `timeout` for the next `WorkerInput` and releases its command slot if it carried a `WorkerCommand`.
    fn recv_timeout_worker_input(
        &self,
        timeout: Duration,
    ) -> Result<WorkerInput, RecvTimeoutError> {
        let input = self.worker_rx.recv_timeout(timeout)?;
        self.account_received_input(&input);
        Ok(input)
    }

    /// Polls one immediately ready `WorkerInput` without blocking and releases its command slot if it carried a `WorkerCommand`.
    fn try_recv_worker_input(&self) -> Result<WorkerInput, TryRecvError> {
        let input = self.worker_rx.try_recv()?;
        self.account_received_input(&input);
        Ok(input)
    }

    fn run(mut self) {
        let mut current_active = self.host_is_active.load(Ordering::Relaxed);
        apply_thread_qos(ThreadQosClass::for_active(current_active));
        let mut pending_outputs: Vec<(SessionId, Vec<u8>)> = Vec::new();

        while !self.shutdown_flag.load(Ordering::SeqCst) {
            self.sync_worker_qos(&mut current_active);
            if self.idle_empty && self.connection.is_none() {
                self.pending_reconnect_reason = None;
                self.set_status(RemoteConnectionStatus::Disconnected);
                match self.recv_worker_input() {
                    Ok(WorkerInput::Shutdown) | Err(_) => break,
                    Ok(WorkerInput::Command(command)) => self.handle_command(*command),
                    Ok(WorkerInput::WireBatch { .. } | WorkerInput::Disconnected { .. }) => {}
                }
                continue;
            }

            if let Some(reason) = self.pending_reconnect_reason.take() {
                // Saturate attempt counter at u32::MAX for display-only reconnect telemetry.
                self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
                self.set_status(RemoteConnectionStatus::Reconnecting {
                    attempt: self.reconnect_attempt,
                    last_error: Some(reason),
                });
                if self.sleep_backoff_or_drain_commands(self.current_backoff) {
                    break;
                }
                if self.connection.is_none() {
                    // Clamp exponential backoff at MAX_RECONNECT_BACKOFF so lid-open recovery stays responsive.
                    self.current_backoff = self
                        .current_backoff
                        .saturating_mul(RECONNECT_BACKOFF_MULTIPLIER)
                        .min(MAX_RECONNECT_BACKOFF);
                }
            }

            if self.connection.is_none()
                && let Err(err) = self.establish_connection()
            {
                self.pending_reconnect_reason = Some(err.to_string());
                self.fail_deferred_spawns(&err);
                continue;
            }

            if self.flush_output_backlogs() {
                self.signal_wakeup();
            }
            let timeout = self.time_until_next_timer();
            match self.recv_timeout_worker_input(timeout) {
                Ok(first_input) => {
                    let mut should_shutdown = false;
                    let mut needs_wakeup = false;
                    let mut drained_inputs = 0usize;
                    let mut next_input = Some(first_input);

                    while let Some(input) = next_input {
                        match input {
                            WorkerInput::Shutdown => {
                                self.flush_pending_outputs(&mut pending_outputs, &mut needs_wakeup);
                                should_shutdown = true;
                                break;
                            }
                            WorkerInput::Command(command) => {
                                self.flush_pending_outputs(&mut pending_outputs, &mut needs_wakeup);
                                self.handle_command(*command);
                            }
                            WorkerInput::WireBatch { generation, events } => {
                                if self
                                    .connection
                                    .as_ref()
                                    .is_some_and(|conn| conn.generation == generation)
                                {
                                    self.confirm_handshake_if_needed();
                                    if self
                                        .connection
                                        .as_ref()
                                        .is_some_and(|conn| conn.generation == generation)
                                    {
                                        self.handle_wire_batch(
                                            generation,
                                            events,
                                            &mut pending_outputs,
                                            &mut needs_wakeup,
                                        );
                                    }
                                }
                            }
                            WorkerInput::Disconnected { generation, reason } => {
                                if self
                                    .connection
                                    .as_ref()
                                    .is_some_and(|conn| conn.generation == generation)
                                {
                                    self.flush_pending_outputs(
                                        &mut pending_outputs,
                                        &mut needs_wakeup,
                                    );
                                    self.mark_disconnected(reason);
                                }
                            }
                        }

                        drained_inputs += 1;
                        if self.shutdown_flag.load(Ordering::SeqCst)
                            || self.connection.is_none()
                            || self.idle_empty
                            || drained_inputs >= MAX_WORKER_INPUTS_PER_DRAIN_CYCLE
                        {
                            break;
                        }
                        next_input = self.try_recv_worker_input().ok();
                    }

                    self.flush_pending_outputs(&mut pending_outputs, &mut needs_wakeup);
                    if needs_wakeup {
                        self.signal_wakeup();
                    }
                    if should_shutdown || self.shutdown_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    self.advance_pending_redraws();
                    self.expire_stalled_spawns();
                    if self.connection.is_some()
                        && !self.has_in_flight_list_panes()
                        && self.time_until_next_liveness_poll().is_zero()
                    {
                        self.trigger_liveness_poll();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.advance_pending_redraws();
                    self.expire_stalled_spawns();
                    if self.connection.is_some()
                        && !self.has_in_flight_list_panes()
                        && self.time_until_next_liveness_poll().is_zero()
                    {
                        self.trigger_liveness_poll();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        while let Ok(input) = self.try_recv_worker_input() {
            match input {
                WorkerInput::Command(command) => match *command {
                    WorkerCommand::CloseSession {
                        session_id,
                        force_kill,
                    } => {
                        self.handle_command(WorkerCommand::CloseSession {
                            session_id,
                            force_kill,
                        });
                    }
                    WorkerCommand::SpawnSession { config, .. } => {
                        self.fail_spawn(
                            config.session_id,
                            &CoreError::backend(
                                "spawn tmux session",
                                format!("host {} is shutting down", self.host_config.id),
                            ),
                        );
                    }
                    _ => {}
                },
                WorkerInput::Shutdown => break,
                _ => {}
            }
        }

        let shutdown_err = CoreError::backend(
            "spawn tmux session",
            format!("host {} is shutting down", self.host_config.id),
        );
        self.fail_deferred_spawns(&shutdown_err);

        // Detach cleanly on shutdown so `tmux` sessions outlive local app restarts.
        if let Some(mut conn) = self.connection.take() {
            let _ = conn.write_raw(&encode_detach_client());
            drop(conn);
        }
        if let Ok(mut guard) = self.force_shutdown.lock() {
            guard.take();
        }
        self.set_status(RemoteConnectionStatus::Disconnected);
        self.worker_exited.store(true, Ordering::Release);
    }

    fn confirm_handshake_if_needed(&mut self) {
        let should_confirm = self
            .connection
            .as_ref()
            .is_some_and(|conn| !conn.handshake_confirmed);
        if !should_confirm {
            return;
        }
        if let Some(conn) = self.connection.as_mut() {
            conn.handshake_confirmed = true;
        }
        let deferred_spawns = std::mem::take(&mut self.deferred_spawns);
        self.reconnect_attempt = 0;
        self.current_backoff = self.initial_reconnect_backoff;
        self.set_status(RemoteConnectionStatus::Connected);

        let was_spawning = !self.spawning.is_empty();
        let mut remaining = deferred_spawns.into_iter();
        while let Some(deferred) = remaining.next() {
            let closed_while_connecting =
                self.spawning
                    .get(&deferred.session_id)
                    .is_some_and(|pending| {
                        pending
                            .deferred
                            .iter()
                            .any(|cmd| matches!(cmd, WorkerCommand::CloseSession { .. }))
                    });
            if closed_while_connecting {
                self.spawning.remove(&deferred.session_id);
                continue;
            }
            let write_result = match self.connection.as_mut() {
                Some(conn) => conn.write_raw(&deferred.command),
                None => Err(CoreError::backend(
                    "spawn remote session",
                    format!("remote host {} is not connected", self.host_config.id),
                )),
            };
            if let Err(err) = write_result {
                let msg = err.to_string();
                self.fail_spawn(deferred.session_id, &err);
                self.deferred_spawns.extend(remaining);
                self.mark_disconnected(msg);
                return;
            }
            if let Some(conn) = self.connection.as_mut() {
                conn.pending_commands
                    .push_back(PendingCommand::SpawnWindow {
                        session_id: deferred.session_id,
                        size: deferred.size,
                        output_tx: deferred.output_tx,
                    });
            }
            if let Some(pending) = self.spawning.get_mut(&deferred.session_id) {
                pending.deadline = Some(Instant::now() + SPAWN_REPLY_DEADLINE);
            }
        }
        if was_spawning && self.spawning.is_empty() {
            self.on_spawning_drained();
        }
    }

    fn establish_connection(&mut self) -> Result<(), CoreError> {
        let transport_conn = self.transport.connect()?;
        // Wrap around u64 generation counter; stale reader generations only live briefly.
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        // Share shutdown hook so Drop can unblock stalled transport I/O if needed.
        let shutdown_cell = Arc::new(Mutex::new(Some(transport_conn.shutdown)));
        let drop_shutdown_cell = Arc::clone(&shutdown_cell);
        let conn_shutdown: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Ok(mut guard) = drop_shutdown_cell.lock()
                && let Some(shutdown) = guard.take()
            {
                shutdown();
            }
        });
        if let Ok(mut guard) = self.force_shutdown.lock() {
            let force_cell = Arc::clone(&shutdown_cell);
            *guard = Some(Box::new(move || {
                if let Ok(mut inner) = force_cell.lock()
                    && let Some(shutdown) = inner.take()
                {
                    shutdown();
                }
            }));
        }

        let mut active = ActiveConnection {
            generation,
            handshake_confirmed: false,
            stdin: Some(transport_conn.stdin),
            shutdown: Some(conn_shutdown),
            pending_commands: VecDeque::new(),
        };

        // Spawn stdout reader BEFORE writing commands so large capture-pane responses can never deadlock the pipe.
        self.spawn_reader_thread(generation, transport_conn.stdout)?;

        let pause_cmd = encode_refresh_client_pause_after(self.host_config.pause_after_secs);
        active.write_command(&pause_cmd, PendingCommand::Ignore)?;
        if self.options.configure_isolated_server {
            for init_cmd in build_local_tmux_server_init_commands() {
                active.write_command(&init_cmd, PendingCommand::Ignore)?;
            }
        }
        active.write_command(&encode_list_panes(), PendingCommand::ListPanes)?;

        let mut bound_ids: Vec<SessionId> = self
            .sessions_by_id
            .iter()
            .filter(|(_, bound)| !bound.exited)
            .map(|(&session_id, _)| session_id)
            .collect();
        bound_ids.sort();

        for session_id in bound_ids {
            if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                bound.pending_redraw = None;
                bound.needs_resync = false;
                bound.pending_resync_modes = None;
                let resize_cmd = encode_refresh_client_size(Some(&bound.window_id), bound.size)
                    .map_err(CoreError::from)?;
                active.write_command(&resize_cmd, PendingCommand::Ignore)?;
                queue_pane_resync(&mut active, bound, session_id, true)?;
            }
        }

        self.flow.clear();
        self.pending_reconnect_reason = None;
        self.pending_liveness_refresh = false;
        self.connection = Some(active);
        self.set_status(RemoteConnectionStatus::Connecting);
        self.liveness_backoff.reset();
        self.last_liveness_poll = Instant::now();
        Ok(())
    }

    fn spawn_reader_thread(
        &self,
        generation: u64,
        mut stdout: Box<dyn Read + Send>,
    ) -> Result<(), CoreError> {
        let tx = self.worker_tx.clone();
        let reader_active = Arc::clone(&self.host_is_active);
        let thread_name = format!("owo-mux-tmux-read-{}-{generation}", self.host_config.id);
        let mut buffer = vec![0_u8; TMUX_READ_BUFFER_BYTES];
        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
        thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut current_active = reader_active.load(Ordering::Relaxed);
                apply_thread_qos(ThreadQosClass::for_active(current_active));
                let _ = ready_tx.send(());
                let mut parser = TmuxControlParser::new();

                loop {
                    let desired_active = reader_active.load(Ordering::Relaxed);
                    sync_thread_qos_for_active(desired_active, &mut current_active);
                    match stdout.read(&mut buffer) {
                        Ok(0) => {
                            match parser.finish() {
                                Ok(events) => {
                                    if !events.is_empty()
                                        && tx
                                            .send(WorkerInput::WireBatch { generation, events })
                                            .is_err()
                                    {
                                        return;
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(WorkerInput::Disconnected {
                                        generation,
                                        reason: format!("tmux protocol EOF parse error: {err}"),
                                    });
                                    return;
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
                                if !events.is_empty()
                                    && tx
                                        .send(WorkerInput::WireBatch { generation, events })
                                        .is_err()
                                {
                                    return;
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
        let _ = ready_rx.recv();
        Ok(())
    }

    fn mark_disconnected(&mut self, reason: String) {
        owo_mux_core::log_session_error(
            "remote_tmux::mark_disconnected",
            None,
            Some(self.host_config.id.as_str()),
            &reason,
        );
        self.flow.clear();
        self.pending_liveness_refresh = false;
        for bound in self.sessions_by_id.values_mut() {
            bound.pending_capture_syncs = 0;
            bound.pending_resync_modes = None;
            bound.pending_redraw = None;
        }
        if let Some(mut conn) = self.connection.take() {
            while let Some(pending) = conn.pending_commands.pop_front() {
                if let PendingCommand::SpawnWindow { session_id, .. } = pending {
                    self.fail_spawn(
                        session_id,
                        &CoreError::backend(
                            "remote tmux disconnected before spawn completed",
                            reason.clone(),
                        ),
                    );
                }
            }
            drop(conn);
        }
        if let Ok(mut guard) = self.force_shutdown.lock() {
            guard.take();
        }
        self.pending_reconnect_reason = Some(reason);
    }

    /// Sleeps out a reconnect backoff while still serving commands and flushing output parked before the drop; returns `true` once the command channel closes.
    fn sleep_backoff_or_drain_commands(&mut self, duration: Duration) -> bool {
        let Some(deadline) = Instant::now().checked_add(duration) else {
            return true;
        };
        while Instant::now() < deadline {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice = remaining.min(BACKOFF_SLEEP_SLICE);
            match self.recv_timeout_worker_input(slice) {
                Ok(WorkerInput::Shutdown) => return true,
                Ok(WorkerInput::Command(command)) => {
                    self.handle_command(*command);
                    if self.connection.is_some() {
                        return false;
                    }
                }
                Ok(WorkerInput::WireBatch { .. } | WorkerInput::Disconnected { .. }) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return true,
            }
            if self.flush_output_backlogs() {
                self.signal_wakeup();
            }
        }
        false
    }

    fn bind_pane(
        &mut self,
        session_id: SessionId,
        pane: &TmuxPaneInfo,
        size: TerminalSize,
        adopted: bool,
        pending_capture_syncs: usize,
        output_tx: SyncSender<Vec<u8>>,
    ) {
        let pane_id = pane.pane_id.clone();
        self.closed_panes.remove(&pane_id);
        self.announced_panes.insert(pane_id.clone());
        self.session_by_pane.insert(pane_id.clone(), session_id);
        self.sessions_by_id.insert(
            session_id,
            BoundPane {
                pane_id: pane_id.clone(),
                window_id: pane.window_id.clone(),
                last_pane_info: pane.clone(),
                size,
                adopted,
                exited: pane.is_dead,
                pending_capture_syncs,
                pending_resync_modes: None,
                pending_redraw: None,
                needs_resync: false,
                passthrough: TmuxPassthroughUnwrapper::new(),
                output_tx,
                backlog: VecDeque::new(),
                backlog_bytes: 0,
                pending_input: VecDeque::new(),
                pending_input_bytes: 0,
            },
        );
        if let Ok(mut sessions) = self.known_sessions.lock() {
            sessions.insert(session_id);
        }
        if let Ok(mut pane_ids) = self.session_pane_ids.lock() {
            pane_ids.insert(session_id, pane_id.clone());
        }
        if let Ok(mut infos) = self.session_pane_infos.lock() {
            infos.insert(
                session_id,
                (
                    DiscoveredRemotePane {
                        host_id: self.host_config.id.clone(),
                        pane: pane.clone(),
                    },
                    adopted,
                ),
            );
        }
        if let Ok(mut unattached) = self.unattached_live_panes.lock() {
            let before_len = unattached.len();
            unattached.retain(|entry| entry.pane.pane_id != pane_id);
            if unattached.len() != before_len {
                self.unattached_dirty.store(true, Ordering::Release);
            }
        }
        let _ = self.update_session_runtime_metadata(session_id, pane);
    }

    /// Atomically updates cached liveness, working directory (`#{pane_current_path}`), foreground command (`#{pane_current_command}`), and pane title (`#{pane_title}`), returning `true` when any field changed.
    fn update_session_runtime_metadata(&self, session_id: SessionId, pane: &TmuxPaneInfo) -> bool {
        let mut changed = false;
        if let Ok(mut map) = self.session_runtime_metadata.lock() {
            let previous_cwd = map
                .get(&session_id)
                .and_then(|existing| existing.working_directory.as_deref());
            let next = runtime_metadata_from_pane(pane, previous_cwd);
            if map.get(&session_id) != Some(&next) {
                map.insert(session_id, next);
                changed = true;
            }
        }
        if changed {
            self.metadata_dirty.store(true, Ordering::Release);
            self.signal_wakeup();
        }
        changed
    }

    fn handle_command(&mut self, command: WorkerCommand) {
        self.liveness_backoff.record_activity();
        if let Some(pending) = command
            .pane_session_id()
            .and_then(|session_id| self.spawning.get_mut(&session_id))
        {
            if pending.deferred.len() < MAX_QUEUED_WORKER_COMMANDS
                || matches!(command, WorkerCommand::CloseSession { .. })
            {
                pending.deferred.push(command);
            } else {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "remote_tmux",
                    None,
                    None,
                    &format!(
                        "owo-mux remote tmux ({}) dropped a command for a Session still spawning",
                        self.host_config.id
                    ),
                );
            }
            return;
        }
        match command {
            WorkerCommand::SpawnSession { config, output_tx } => {
                let session_id = config.session_id;
                if self.sessions_by_id.contains_key(&session_id) {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "remote_tmux",
                        None,
                        None,
                        &format!(
                            "owo-mux remote tmux ({}) ignored a duplicate spawn of a bound Session",
                            self.host_config.id
                        ),
                    );
                    return;
                }
                let working_dir = config
                    .working_directory
                    .as_deref()
                    .or(self.host_config.default_working_directory.as_deref());
                let session_id_env = config.session_id.raw().to_string();
                let cmd_result = if self.options.configure_isolated_server {
                    let shim_env = match (&config.program, std::env::var_os("HOME")) {
                        (None, Some(home)) if !home.is_empty() => zsh_shim_env(
                            &LocalPtySessionBackend::default_login_shell(),
                            Path::new(&home),
                            std::env::var_os("ZDOTDIR"),
                        ),
                        _ => Vec::new(),
                    };
                    let shim_env: Vec<(String, String)> = shim_env
                        .into_iter()
                        .filter_map(|(key, value)| {
                            Some((key.into_string().ok()?, value.into_string().ok()?))
                        })
                        .collect();
                    let env_vars: Vec<(&str, &str)> =
                        std::iter::once((OWO_MUX_SESSION_ID_ENV, session_id_env.as_str()))
                            .chain(
                                shim_env
                                    .iter()
                                    .map(|(key, value)| (key.as_str(), value.as_str())),
                            )
                            .collect();
                    encode_new_window_with_env(
                        config.title.as_deref(),
                        working_dir,
                        config.program.as_deref(),
                        &config.args,
                        &env_vars,
                    )
                } else {
                    encode_new_window(
                        config.title.as_deref(),
                        working_dir,
                        config.program.as_deref(),
                        &config.args,
                    )
                };
                let cmd_str = match cmd_result {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        self.fail_spawn(session_id, &CoreError::from(err));
                        return;
                    }
                };
                if self.idle_empty {
                    self.idle_empty = false;
                    self.connection.take();
                    self.kill_bootstrap_pane_on_next_list = true;
                    if let Err(err) = self.establish_connection() {
                        self.idle_empty = true;
                        self.kill_bootstrap_pane_on_next_list = false;
                        self.fail_spawn(session_id, &err);
                        return;
                    }
                } else if self.connection.is_none() {
                    self.pending_reconnect_reason = None;
                    if let Err(err) = self.establish_connection() {
                        self.pending_reconnect_reason = Some(err.to_string());
                        self.fail_spawn(session_id, &err);
                        return;
                    }
                }
                let Some(conn) = self.connection.as_mut() else {
                    self.fail_spawn(
                        session_id,
                        &CoreError::backend(
                            "spawn remote session",
                            format!("remote host {} is not connected", self.host_config.id),
                        ),
                    );
                    return;
                };
                if !conn.handshake_confirmed {
                    self.deferred_spawns.push_back(DeferredSpawn {
                        session_id,
                        command: cmd_str,
                        size: config.initial_size,
                        output_tx,
                    });
                    self.spawning.insert(
                        session_id,
                        PendingSpawn {
                            deadline: None,
                            deferred: Vec::new(),
                        },
                    );
                    return;
                }
                if let Err(err) = conn.write_raw(&cmd_str) {
                    let msg = err.to_string();
                    self.fail_spawn(session_id, &err);
                    self.mark_disconnected(msg);
                    return;
                }
                conn.pending_commands
                    .push_back(PendingCommand::SpawnWindow {
                        session_id,
                        size: config.initial_size,
                        output_tx,
                    });
                self.spawning.insert(
                    session_id,
                    PendingSpawn {
                        deadline: Some(Instant::now() + SPAWN_REPLY_DEADLINE),
                        deferred: Vec::new(),
                    },
                );
            }
            WorkerCommand::AdoptPane {
                session_id,
                pane,
                size,
                output_tx,
            } => {
                if self.sessions_by_id.contains_key(&session_id)
                    || self.session_by_pane.contains_key(&pane.pane_id)
                {
                    return;
                }
                let pane_id = pane.pane_id.clone();
                let window_id = pane.window_id.clone();
                self.bind_pane(session_id, &pane, size, true, 0, output_tx);

                let write_err = if let (Some(conn), Some(bound)) = (
                    self.connection.as_mut(),
                    self.sessions_by_id.get_mut(&session_id),
                ) {
                    let initial_step = if self.options.configure_isolated_server {
                        encode_set_remain_on_exit(&pane_id, true)
                            .map_err(CoreError::from)
                            .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                    } else {
                        Ok(())
                    };
                    initial_step
                        .and_then(|()| {
                            encode_refresh_client_size(Some(&window_id), size)
                                .map_err(CoreError::from)
                        })
                        .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                        .and_then(|()| queue_pane_resync(conn, bound, session_id, false))
                        .err()
                } else {
                    None
                };

                if let Some(err) = write_err {
                    self.mark_disconnected(err.to_string());
                }

                if pane.is_dead {
                    self.emit_lifecycle(SessionOutputEvent::Exited {
                        session_id,
                        exit_code: pane.effective_exit_code(),
                    });
                }
            }
            WorkerCommand::WriteInput { session_id, bytes } => {
                let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                    return;
                };
                if bound.exited {
                    let message = format!(
                        "cannot send input to exited pane {} on host {}",
                        bound.pane_id, self.host_config.id
                    );
                    owo_mux_core::log_session_error(
                        "remote_tmux::write_input",
                        Some(session_id),
                        Some(self.host_config.id.as_str()),
                        &message,
                    );
                    self.emit_lifecycle(SessionOutputEvent::Error {
                        session_id,
                        message,
                    });
                    return;
                }
                let should_queue = self
                    .connection
                    .as_ref()
                    .is_none_or(|conn| !conn.handshake_confirmed)
                    || !bound.pending_input.is_empty();
                if should_queue {
                    match bound
                        .pending_input_bytes
                        .checked_add(bytes.len())
                        .filter(|&total| total <= MAX_PENDING_RECONNECT_INPUT_BYTES)
                    {
                        Some(total) => {
                            bound.pending_input.push_back(bytes);
                            bound.pending_input_bytes = total;
                        }
                        None => {
                            let message = format!(
                                "reconnect input queue for host {} exceeded {} byte limit",
                                self.host_config.id, MAX_PENDING_RECONNECT_INPUT_BYTES
                            );
                            owo_mux_core::log_session_error(
                                "remote_tmux::write_input",
                                Some(session_id),
                                Some(self.host_config.id.as_str()),
                                &message,
                            );
                            self.emit_lifecycle(SessionOutputEvent::Error {
                                session_id,
                                message,
                            });
                        }
                    }
                    return;
                }
                let commands = match encode_send_keys_hex(&bound.pane_id, &bytes) {
                    Ok(commands) => commands,
                    Err(err) => {
                        let message = format!("failed to encode tmux send-keys: {err}");
                        owo_mux_core::log_session_error(
                            "remote_tmux::write_input",
                            Some(session_id),
                            Some(self.host_config.id.as_str()),
                            &message,
                        );
                        self.emit_lifecycle(SessionOutputEvent::Error {
                            session_id,
                            message,
                        });
                        return;
                    }
                };
                let Some(conn) = self.connection.as_mut() else {
                    return;
                };
                if let Err(err) = conn.write_send_keys_commands(session_id, &commands) {
                    let message = format!(
                        "failed to send input to remote host {}: {err}",
                        self.host_config.id
                    );
                    owo_mux_core::log_session_error(
                        "remote_tmux::write_input",
                        Some(session_id),
                        Some(self.host_config.id.as_str()),
                        &message,
                    );
                    self.emit_lifecycle(SessionOutputEvent::Error {
                        session_id,
                        message,
                    });
                    self.mark_disconnected(err.to_string());
                }
            }
            WorkerCommand::ResizeSession { session_id, size } => {
                let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                    return;
                };
                bound.size = size;
                bound.pending_redraw = None;
                let window_id = bound.window_id.clone();
                let write_err = if let Some(conn) = self.connection.as_mut() {
                    encode_refresh_client_size(Some(&window_id), size)
                        .map_err(CoreError::from)
                        .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                        .err()
                } else {
                    None
                };
                if let Some(err) = write_err {
                    self.mark_disconnected(err.to_string());
                }
            }
            WorkerCommand::ForceRedrawSession { session_id, size } => {
                let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                    return;
                };
                if bound.exited {
                    return;
                }
                bound.size = size;
                bound.passthrough.clear();
                bound.needs_resync = false;
                if self.connection.is_none() {
                    bound.pending_redraw = None;
                    return;
                }
                let window_id = bound.window_id.clone();
                let bounce_size = compute_redraw_bounce_size(size);
                let restore_at =
                    bounce_size.and_then(|_| Instant::now().checked_add(TMUX_REDRAW_RESTORE_DELAY));
                if let (Some(bounce), Some(at)) = (bounce_size, restore_at) {
                    bound.pending_redraw = Some(PendingRedrawStage::RestoreSize { at });
                    let write_err = if let Some(conn) = self.connection.as_mut() {
                        encode_refresh_client_size(Some(&window_id), bounce)
                            .map_err(CoreError::from)
                            .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                            .err()
                    } else {
                        None
                    };
                    if let Some(err) = write_err {
                        self.mark_disconnected(err.to_string());
                    }
                } else {
                    bound.pending_redraw = None;
                    let write_err = if let Some(conn) = self.connection.as_mut() {
                        encode_refresh_client_size(Some(&window_id), size)
                            .map_err(CoreError::from)
                            .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                            .and_then(|()| queue_pane_resync(conn, bound, session_id, true))
                            .err()
                    } else {
                        None
                    };
                    if let Some(err) = write_err {
                        self.mark_disconnected(err.to_string());
                    }
                }
            }
            WorkerCommand::RefreshMetadata => {
                self.trigger_liveness_poll();
            }
            WorkerCommand::CloseSession {
                session_id,
                force_kill,
            } => {
                let Some(bound) = self.sessions_by_id.remove(&session_id) else {
                    return;
                };
                self.session_by_pane.remove(&bound.pane_id);
                self.closed_panes.insert(bound.pane_id.clone());
                if let Ok(mut sessions) = self.known_sessions.lock() {
                    sessions.remove(&session_id);
                }
                if let Ok(mut metadata) = self.session_runtime_metadata.lock() {
                    metadata.remove(&session_id);
                }
                if let Ok(mut pane_ids) = self.session_pane_ids.lock() {
                    pane_ids.remove(&session_id);
                }
                if let Ok(mut infos) = self.session_pane_infos.lock() {
                    infos.remove(&session_id);
                }
                if bound.adopted
                    && !force_kill
                    && !self.options.kill_adopted_on_close
                    && !bound.exited
                {
                    let pane_info = DiscoveredRemotePane {
                        host_id: self.host_config.id.clone(),
                        pane: bound.last_pane_info,
                    };
                    if let Ok(mut unattached) = self.unattached_live_panes.lock()
                        && upsert_discovered_pane(&mut unattached, pane_info)
                    {
                        self.unattached_dirty.store(true, Ordering::Release);
                        self.signal_wakeup();
                    }
                }
                // A spawn still in flight keeps the connection: going idle would drop its `new-window` reply.
                if self.options.kill_adopted_on_close
                    && self.sessions_by_id.is_empty()
                    && self.spawning.is_empty()
                {
                    self.idle_empty = true;
                    self.closed_panes.clear();
                    self.announced_panes.clear();
                }
                // Only kill panes spawned by OwO Mux unless `kill_adopted_on_close` owns the server (`owo-mux-local`) or Clear All requested force-kill.
                if force_kill || !bound.adopted || self.options.kill_adopted_on_close {
                    let write_err = if let Some(conn) = self.connection.as_mut() {
                        encode_kill_pane(&bound.pane_id)
                            .map_err(CoreError::from)
                            .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                            .err()
                    } else {
                        None
                    };
                    if let Some(err) = write_err {
                        self.mark_disconnected(err.to_string());
                    }
                }
            }
        }
    }

    /// Processes a batched vector of wire events, coalescing consecutive pane outputs up to 64 KiB
    /// and flushing before any non-output event to preserve causal ordering.
    fn handle_wire_batch(
        &mut self,
        generation: u64,
        events: Vec<TmuxControlEvent>,
        pending_outputs: &mut Vec<(SessionId, Vec<u8>)>,
        needs_wakeup: &mut bool,
    ) {
        for event in events {
            match event {
                TmuxControlEvent::Output { pane_id, bytes }
                | TmuxControlEvent::ExtendedOutput { pane_id, bytes, .. } => {
                    self.handle_wire_output(&pane_id, bytes, pending_outputs, needs_wakeup);
                }
                other => {
                    self.flush_pending_outputs(pending_outputs, needs_wakeup);
                    self.handle_wire_event(other);
                    if !self
                        .connection
                        .as_ref()
                        .is_some_and(|conn| conn.generation == generation)
                    {
                        break;
                    }
                }
            }
        }
    }

    /// Unwraps passthrough framing for one `%output`/`%extended-output` event and appends into the per-pane coalesce buffer.
    fn handle_wire_output(
        &mut self,
        pane_id: &str,
        bytes: Vec<u8>,
        pending_outputs: &mut Vec<(SessionId, Vec<u8>)>,
        needs_wakeup: &mut bool,
    ) {
        self.liveness_backoff.record_activity();
        let Some(&session_id) = self.session_by_pane.get(pane_id) else {
            return;
        };
        let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
            return;
        };
        if bound.pending_capture_syncs > 0 || bound.pending_redraw.is_some() {
            return;
        }
        let clean_bytes = bound.passthrough.feed(bytes);
        if !clean_bytes.is_empty() {
            self.queue_coalesced_output(session_id, clean_bytes, pending_outputs, needs_wakeup);
        }
    }

    /// Coalesces consecutive decoded bytes per `session_id` up to `MAX_COALESCED_WORKER_OUTPUT_BYTES` before sending.
    fn queue_coalesced_output(
        &mut self,
        session_id: SessionId,
        clean_bytes: Vec<u8>,
        pending_outputs: &mut Vec<(SessionId, Vec<u8>)>,
        needs_wakeup: &mut bool,
    ) {
        if let Some(pos) = pending_outputs.iter().position(|(id, _)| *id == session_id) {
            let existing_len = pending_outputs[pos].1.len();
            if existing_len
                .checked_add(clean_bytes.len())
                .is_none_or(|sum| sum > MAX_COALESCED_WORKER_OUTPUT_BYTES)
            {
                let flushed = std::mem::take(&mut pending_outputs[pos].1);
                if !flushed.is_empty() && self.try_send_output_chunk(session_id, flushed) {
                    *needs_wakeup = true;
                }
                if clean_bytes.len() >= MAX_COALESCED_WORKER_OUTPUT_BYTES {
                    if self.try_send_output_chunk(session_id, clean_bytes) {
                        *needs_wakeup = true;
                    }
                    pending_outputs.swap_remove(pos);
                } else {
                    pending_outputs[pos].1 = clean_bytes;
                }
            } else {
                pending_outputs[pos].1.extend_from_slice(&clean_bytes);
                if pending_outputs[pos].1.len() >= MAX_COALESCED_WORKER_OUTPUT_BYTES {
                    let (_, flushed) = pending_outputs.swap_remove(pos);
                    if self.try_send_output_chunk(session_id, flushed) {
                        *needs_wakeup = true;
                    }
                }
            }
            return;
        }

        if clean_bytes.len() >= MAX_COALESCED_WORKER_OUTPUT_BYTES {
            if self.try_send_output_chunk(session_id, clean_bytes) {
                *needs_wakeup = true;
            }
        } else {
            pending_outputs.push((session_id, clean_bytes));
        }
    }

    /// Flushes every accumulated per-pane output buffer into its bounded session channel.
    fn flush_pending_outputs(
        &mut self,
        pending_outputs: &mut Vec<(SessionId, Vec<u8>)>,
        needs_wakeup: &mut bool,
    ) {
        for (session_id, bytes) in pending_outputs.drain(..) {
            if !bytes.is_empty() && self.try_send_output_chunk(session_id, bytes) {
                *needs_wakeup = true;
            }
        }
    }

    fn handle_wire_event(&mut self, event: TmuxControlEvent) {
        if owo_mux_core::is_log_level_enabled(owo_mux_core::LogLevel::Debug)
            && !matches!(
                event,
                TmuxControlEvent::Output { .. } | TmuxControlEvent::ExtendedOutput { .. }
            )
        {
            let mut fields = serde_json::Map::new();
            fields.insert(
                "host_id".into(),
                serde_json::Value::String(self.host_config.id.as_str().to_owned()),
            );
            let kind = match &event {
                TmuxControlEvent::CommandResponse(block) => {
                    fields.insert(
                        "command_number".into(),
                        serde_json::Value::from(block.command_number),
                    );
                    fields.insert("is_error".into(), serde_json::Value::Bool(block.is_error));
                    "command_response"
                }
                TmuxControlEvent::Pause { pane_id } => {
                    fields.insert("pane_id".into(), serde_json::Value::String(pane_id.clone()));
                    "pause"
                }
                TmuxControlEvent::Continue { pane_id } => {
                    fields.insert("pane_id".into(), serde_json::Value::String(pane_id.clone()));
                    "continue"
                }
                TmuxControlEvent::WindowAdd { .. } => "window_add",
                TmuxControlEvent::WindowClose { .. } => "window_close",
                TmuxControlEvent::WindowRenamed { .. } => "window_renamed",
                TmuxControlEvent::LayoutChange(_) => "layout_change",
                TmuxControlEvent::SessionsChanged => "sessions_changed",
                TmuxControlEvent::SessionChanged { .. } => "session_changed",
                TmuxControlEvent::SessionRenamed { .. } => "session_renamed",
                TmuxControlEvent::Exit { .. } => "exit",
                TmuxControlEvent::ControlModeEntered => "control_mode_entered",
                TmuxControlEvent::ControlModeExited => "control_mode_exited",
                TmuxControlEvent::Other { .. } => "other",
                TmuxControlEvent::Output { .. } | TmuxControlEvent::ExtendedOutput { .. } => {
                    "output"
                }
            };
            fields.insert("event_kind".into(), serde_json::Value::String(kind.into()));
            owo_mux_core::log_structured(
                owo_mux_core::LogLevel::Debug,
                "mux::tmux",
                "tmux.ipc_event",
                None,
                fields,
            );
        }
        match event {
            TmuxControlEvent::Output { .. } | TmuxControlEvent::ExtendedOutput { .. } => {}
            TmuxControlEvent::CommandResponse(block) => {
                self.handle_command_response(block);
            }
            TmuxControlEvent::Pause { pane_id } => {
                if let Ok(Some(recovery)) = self.flow.on_pause(&pane_id) {
                    let target_session = self.session_by_pane.get(&pane_id).copied();
                    let write_err = if let Some(conn) = self.connection.as_mut() {
                        let capture_step = match target_session.and_then(|session_id| {
                            self.sessions_by_id
                                .get_mut(&session_id)
                                .map(|bound| (session_id, bound))
                        }) {
                            Some((session_id, bound)) => {
                                queue_pane_resync(conn, bound, session_id, true)
                            }
                            None => conn
                                .write_command(&recovery.capture_command, PendingCommand::Ignore),
                        };
                        capture_step
                            .and_then(|()| {
                                conn.write_command(
                                    &recovery.continue_command,
                                    PendingCommand::Ignore,
                                )
                            })
                            .err()
                    } else {
                        None
                    };
                    if let Some(err) = write_err {
                        self.mark_disconnected(err.to_string());
                    }
                }
            }
            TmuxControlEvent::Continue { pane_id } => {
                self.flow.on_continue(&pane_id);
            }
            TmuxControlEvent::WindowAdd { .. }
            | TmuxControlEvent::WindowClose { .. }
            | TmuxControlEvent::WindowRenamed { .. }
            | TmuxControlEvent::LayoutChange(_)
            | TmuxControlEvent::SessionsChanged => {
                self.liveness_backoff.record_activity();
                self.request_liveness_poll();
            }
            TmuxControlEvent::Exit { reason } => {
                let message = reason.unwrap_or_else(|| "tmux control client exited".to_string());
                self.mark_disconnected(message);
            }
            TmuxControlEvent::SessionChanged { .. } | TmuxControlEvent::SessionRenamed { .. } => {
                self.liveness_backoff.record_activity();
            }
            TmuxControlEvent::ControlModeEntered
            | TmuxControlEvent::ControlModeExited
            | TmuxControlEvent::Other { .. } => {}
        }
    }

    fn handle_command_response(&mut self, block: TmuxCommandBlock) {
        if !block.is_client_command() {
            return;
        }
        self.extend_in_flight_spawn_deadlines();
        let pending = self
            .connection
            .as_mut()
            .and_then(|conn| conn.pending_commands.pop_front());

        match pending {
            Some(PendingCommand::ListPanes) => {
                if block.is_error {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "remote_tmux",
                        None,
                        None,
                        &format!(
                            "owo-mux remote tmux ({}) list-panes error: {}",
                            self.host_config.id,
                            block.lines.join(" ")
                        ),
                    );
                    self.flush_pending_liveness_refresh();
                    return;
                }
                // Parse each pane row individually so one malformed title cannot break discovery for other panes.
                let mut panes = Vec::new();
                for line in &block.lines {
                    if line.is_empty() {
                        continue;
                    }
                    match parse_pane_row(line) {
                        Ok(pane) => panes.push(pane),
                        Err(err) => {
                            owo_mux_core::log_event(
                                owo_mux_core::LogLevel::Error,
                                "remote_tmux",
                                None,
                                None,
                                &format!(
                                    "owo-mux remote tmux ({}) skipping malformed pane row: {err}",
                                    self.host_config.id
                                ),
                            );
                        }
                    }
                }
                self.reconcile_panes(panes);
                self.schedule_pending_resyncs();
                self.flush_pending_liveness_refresh();
            }
            Some(PendingCommand::PaneModes { session_id }) => {
                if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                    bound.pending_resync_modes = if block.is_error {
                        None
                    } else {
                        block.lines.first().and_then(|line| parse_pane_modes(line))
                    };
                }
            }
            Some(PendingCommand::CapturePane {
                session_id,
                clear_first,
            }) => {
                let modes = self.sessions_by_id.get_mut(&session_id).and_then(|bound| {
                    bound.pending_capture_syncs = bound.pending_capture_syncs.saturating_sub(1);
                    if clear_first && !block.is_error {
                        bound.backlog.clear();
                        bound.backlog_bytes = 0;
                    }
                    bound.pending_resync_modes.take()
                });
                if block.is_error {
                    self.emit_lifecycle(SessionOutputEvent::Error {
                        session_id,
                        message: format!("capture-pane failed: {}", block.lines.join(" ")),
                    });
                    return;
                }
                let replay = format_capture_pane_replay(&block.lines, clear_first, modes);
                if !replay.is_empty() {
                    self.emit_output(session_id, replay);
                }
            }
            Some(PendingCommand::SpawnWindow {
                session_id,
                size,
                output_tx,
            }) => {
                let was_spawning = !self.spawning.is_empty();
                let deferred = self
                    .spawning
                    .remove(&session_id)
                    .map(|pending| pending.deferred)
                    .unwrap_or_default();
                if block.is_error {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "remote_tmux",
                        None,
                        None,
                        &format!(
                            "owo-mux remote tmux ({}) SpawnWindow error: session_id={} command_number={} is_error={} lines={:?}",
                            self.host_config.id,
                            session_id.raw(),
                            block.command_number,
                            block.is_error,
                            block.lines
                        ),
                    );
                    self.fail_spawn(
                        session_id,
                        &CoreError::backend("tmux new-window", block.lines.join("\n")),
                    );
                    if was_spawning && self.spawning.is_empty() {
                        self.on_spawning_drained();
                    }
                    return;
                }
                match parse_pane_list(&block.lines) {
                    Ok(mut panes) if !panes.is_empty() => {
                        let pane = panes.remove(0);
                        let pane_id = pane.pane_id.clone();
                        let window_id = pane.window_id.clone();
                        self.bind_pane(session_id, &pane, size, false, 0, output_tx);

                        let write_err = if let Some(conn) = self.connection.as_mut() {
                            encode_set_remain_on_exit(&pane_id, true)
                                .map_err(CoreError::from)
                                .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                                .and_then(|()| {
                                    encode_refresh_client_size(Some(&window_id), size)
                                        .map_err(CoreError::from)
                                })
                                .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                                .err()
                        } else {
                            None
                        };
                        if let Some(err) = write_err {
                            self.mark_disconnected(err.to_string());
                        }
                        for command in deferred {
                            self.handle_command(command);
                        }
                    }
                    Ok(_) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "remote_tmux",
                            None,
                            None,
                            &format!(
                                "owo-mux remote tmux ({}) SpawnWindow empty metadata: session_id={} command_number={} is_error={} lines={:?}",
                                self.host_config.id,
                                session_id.raw(),
                                block.command_number,
                                block.is_error,
                                block.lines
                            ),
                        );
                        self.fail_spawn(
                            session_id,
                            &CoreError::backend(
                                "tmux new-window",
                                "tmux returned empty pane metadata",
                            ),
                        );
                    }
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "remote_tmux",
                            None,
                            None,
                            &format!(
                                "owo-mux remote tmux ({}) SpawnWindow parse error: session_id={} command_number={} is_error={} lines={:?} err={err}",
                                self.host_config.id,
                                session_id.raw(),
                                block.command_number,
                                block.is_error,
                                block.lines
                            ),
                        );
                        self.fail_spawn(session_id, &CoreError::from(err));
                    }
                }
                if was_spawning && self.spawning.is_empty() {
                    self.on_spawning_drained();
                }
            }
            Some(PendingCommand::SendKeys { session_id }) => {
                if block.is_error {
                    let detail = block.lines.join(" ");
                    let message = if detail.is_empty() {
                        "tmux send-keys failed".to_string()
                    } else {
                        format!("tmux send-keys failed: {detail}")
                    };
                    owo_mux_core::log_session_error(
                        "remote_tmux::send_keys",
                        Some(session_id),
                        Some(self.host_config.id.as_str()),
                        &message,
                    );
                    self.emit_lifecycle(SessionOutputEvent::Error {
                        session_id,
                        message,
                    });
                }
            }
            Some(PendingCommand::Ignore) | None => {}
        }
    }

    fn reconcile_panes(&mut self, panes: Vec<TmuxPaneInfo>) {
        let mut live_pane_ids = HashSet::with_capacity(panes.len());
        let mut all_discovered_enqueued = true;
        let mut unattached_live = Vec::new();
        let kill_bootstrap_panes = self.kill_bootstrap_pane_on_next_list;
        if kill_bootstrap_panes {
            self.kill_bootstrap_pane_on_next_list = false;
        }
        let mut bootstrap_panes_to_kill = Vec::new();
        let mut panes_to_flush_input = Vec::new();
        let mut any_pane_active_or_changed = false;

        for pane in panes {
            live_pane_ids.insert(pane.pane_id.clone());

            if let Some(&session_id) = self.session_by_pane.get(&pane.pane_id) {
                let mut bound_adopted = false;
                let mut newly_exited: Option<Option<i32>> = None;
                let mut dropped_dead_input_pane: Option<String> = None;
                if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                    bound.window_id = pane.window_id.clone();
                    bound.last_pane_info = pane.clone();
                    bound_adopted = bound.adopted;
                    if pane.is_dead && !bound.exited {
                        bound.exited = true;
                        any_pane_active_or_changed = true;
                        newly_exited = Some(pane.effective_exit_code());
                    } else if !bound.exited
                        && liveness_from_pane(&pane).is_some_and(|live| live.foreground_job_active)
                    {
                        any_pane_active_or_changed = true;
                    }
                    if !bound.pending_input.is_empty() {
                        if pane.is_dead || bound.exited {
                            bound.pending_input.clear();
                            bound.pending_input_bytes = 0;
                            dropped_dead_input_pane = Some(bound.pane_id.clone());
                        } else {
                            panes_to_flush_input.push(session_id);
                        }
                    }
                }
                if let Some(exit_code) = newly_exited {
                    self.emit_lifecycle(SessionOutputEvent::Exited {
                        session_id,
                        exit_code,
                    });
                }
                if let Some(dead_pane_id) = dropped_dead_input_pane {
                    let message = format!(
                        "discarded queued reconnect input for exited pane {dead_pane_id} on host {}",
                        self.host_config.id
                    );
                    owo_mux_core::log_session_error(
                        "remote_tmux::reconcile_panes",
                        Some(session_id),
                        Some(self.host_config.id.as_str()),
                        &message,
                    );
                    self.emit_lifecycle(SessionOutputEvent::Error {
                        session_id,
                        message,
                    });
                }
                if let Ok(mut infos) = self.session_pane_infos.lock() {
                    infos.insert(
                        session_id,
                        (
                            DiscoveredRemotePane {
                                host_id: self.host_config.id.clone(),
                                pane: pane.clone(),
                            },
                            bound_adopted,
                        ),
                    );
                }
                if self.update_session_runtime_metadata(session_id, &pane) {
                    any_pane_active_or_changed = true;
                }
                continue;
            }

            if kill_bootstrap_panes {
                self.closed_panes.insert(pane.pane_id.clone());
                bootstrap_panes_to_kill.push(pane.pane_id);
                continue;
            }

            let discovered = DiscoveredRemotePane {
                host_id: self.host_config.id.clone(),
                pane: pane.clone(),
            };
            if !pane.is_dead {
                unattached_live.push(discovered.clone());
            }

            let adoptable = !pane.is_dead || self.options.configure_isolated_server;
            if self.host_config.adopt_existing_sessions
                && adoptable
                && self.spawning.is_empty()
                && !self.closed_panes.contains(&pane.pane_id)
                && !self.announced_panes.contains(&pane.pane_id)
            {
                let pane_id = pane.pane_id;
                // Insert into `announced_panes` only after enqueue succeeds so a full queue retries next poll.
                if self.discovered_tx.try_send(discovered).is_ok() {
                    self.announced_panes.insert(pane_id);
                    any_pane_active_or_changed = true;
                    self.signal_wakeup();
                } else {
                    all_discovered_enqueued = false;
                }
            }
        }

        if let Ok(mut guard) = self.unattached_live_panes.lock()
            && *guard != unattached_live
        {
            *guard = unattached_live;
            self.unattached_dirty.store(true, Ordering::Release);
        }

        for pane_id in bootstrap_panes_to_kill {
            let write_err = if let Some(conn) = self.connection.as_mut() {
                encode_kill_pane(&pane_id)
                    .map_err(CoreError::from)
                    .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                    .err()
            } else {
                None
            };
            if let Some(err) = write_err {
                self.mark_disconnected(err.to_string());
                break;
            }
        }

        if all_discovered_enqueued && !self.initial_list_synced.swap(true, Ordering::AcqRel) {
            self.signal_wakeup();
        }

        // Prune closed/unadopted pane IDs no longer present on the remote server (handles server restarts).
        self.closed_panes
            .retain(|pane_id| live_pane_ids.contains(pane_id));
        self.announced_panes.retain(|pane_id| {
            self.session_by_pane.contains_key(pane_id) || live_pane_ids.contains(pane_id)
        });

        // Any bound pane that disappeared completely (e.g. remain-on-exit off) transitioned to exited.
        let disappeared: Vec<SessionId> = self
            .sessions_by_id
            .iter()
            .filter(|(_, bound)| !bound.exited && !live_pane_ids.contains(&bound.pane_id))
            .map(|(&session_id, _)| session_id)
            .collect();

        for session_id in disappeared {
            any_pane_active_or_changed = true;
            let mut dropped_pane_id = None;
            if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                bound.exited = true;
                if !bound.pending_input.is_empty() {
                    bound.pending_input.clear();
                    bound.pending_input_bytes = 0;
                    dropped_pane_id = Some(bound.pane_id.clone());
                }
            }
            if let Some(pane_id) = dropped_pane_id {
                let message = format!(
                    "discarded queued reconnect input for vanished pane {pane_id} on host {}",
                    self.host_config.id
                );
                owo_mux_core::log_session_error(
                    "remote_tmux::reconcile_panes",
                    Some(session_id),
                    Some(self.host_config.id.as_str()),
                    &message,
                );
                self.emit_lifecycle(SessionOutputEvent::Error {
                    session_id,
                    message,
                });
            }
            self.emit_lifecycle(SessionOutputEvent::Exited {
                session_id,
                exit_code: None,
            });
        }

        self.flush_pending_reconnect_input(panes_to_flush_input);

        self.liveness_backoff
            .on_poll_completed(any_pane_active_or_changed);
    }

    /// Flushes queued reconnect input in FIFO order for panes confirmed live by `reconcile_panes`.
    fn flush_pending_reconnect_input(&mut self, mut session_ids: Vec<SessionId>) {
        if session_ids.is_empty() || self.connection.is_none() {
            return;
        }
        session_ids.sort();
        for session_id in session_ids {
            loop {
                let (pane_id, chunk) = match self.sessions_by_id.get_mut(&session_id) {
                    Some(bound) if !bound.exited => match bound.pending_input.pop_front() {
                        Some(chunk) => {
                            bound.pending_input_bytes =
                                bound.pending_input_bytes.saturating_sub(chunk.len());
                            (bound.pane_id.clone(), chunk)
                        }
                        None => break,
                    },
                    _ => break,
                };
                let commands = match encode_send_keys_hex(&pane_id, &chunk) {
                    Ok(commands) => commands,
                    Err(err) => {
                        let message = format!("failed to encode queued tmux send-keys: {err}");
                        owo_mux_core::log_session_error(
                            "remote_tmux::flush_pending_input",
                            Some(session_id),
                            Some(self.host_config.id.as_str()),
                            &message,
                        );
                        self.emit_lifecycle(SessionOutputEvent::Error {
                            session_id,
                            message,
                        });
                        continue;
                    }
                };
                let write_err = self
                    .connection
                    .as_mut()
                    .and_then(|conn| conn.write_send_keys_commands(session_id, &commands).err());
                if let Some(err) = write_err {
                    if let Some(bound) = self.sessions_by_id.get_mut(&session_id) {
                        bound.pending_input_bytes =
                            bound.pending_input_bytes.saturating_add(chunk.len());
                        bound.pending_input.push_front(chunk);
                    }
                    self.mark_disconnected(err.to_string());
                    return;
                }
            }
        }
    }

    fn schedule_pending_resyncs(&mut self) {
        if self.connection.is_none() {
            return;
        }
        let mut to_resync: Vec<SessionId> = self
            .sessions_by_id
            .iter()
            .filter(|(_, bound)| {
                bound.needs_resync
                    && bound.pending_capture_syncs == 0
                    && bound.pending_redraw.is_none()
                    && !bound.exited
            })
            .map(|(&session_id, _)| session_id)
            .collect();
        to_resync.sort();

        for session_id in to_resync {
            let write_err = if let (Some(conn), Some(bound)) = (
                self.connection.as_mut(),
                self.sessions_by_id.get_mut(&session_id),
            ) {
                bound.needs_resync = false;
                queue_pane_resync(conn, bound, session_id, true).err()
            } else {
                None
            };
            if let Some(err) = write_err {
                self.mark_disconnected(err.to_string());
                break;
            }
        }
    }

    /// Executes any due staged hard-redraw transitions (`RestoreSize` -> `CapturePane`) without blocking the worker loop.
    fn advance_pending_redraws(&mut self) {
        if self.connection.is_none()
            || !self
                .sessions_by_id
                .values()
                .any(|bound| bound.pending_redraw.is_some())
        {
            return;
        }
        let now = Instant::now();
        let mut due: Vec<(SessionId, PendingRedrawStage)> = self
            .sessions_by_id
            .iter()
            .filter_map(|(&session_id, bound)| {
                let stage = bound.pending_redraw?;
                let at = match stage {
                    PendingRedrawStage::RestoreSize { at }
                    | PendingRedrawStage::CapturePane { at } => at,
                };
                (at <= now).then_some((session_id, stage))
            })
            .collect();
        due.sort_by_key(|(session_id, _)| *session_id);

        for (session_id, stage) in due {
            match stage {
                PendingRedrawStage::RestoreSize { .. } => {
                    let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                        continue;
                    };
                    if bound.exited {
                        bound.pending_redraw = None;
                        continue;
                    }
                    let target_size = bound.size;
                    let window_id = bound.window_id.clone();
                    let capture_at = Instant::now().checked_add(TMUX_REDRAW_CAPTURE_DELAY);
                    if let Some(at) = capture_at {
                        bound.pending_redraw = Some(PendingRedrawStage::CapturePane { at });
                        let write_err = if let Some(conn) = self.connection.as_mut() {
                            encode_refresh_client_size(Some(&window_id), target_size)
                                .map_err(CoreError::from)
                                .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                                .err()
                        } else {
                            None
                        };
                        if let Some(err) = write_err {
                            self.mark_disconnected(err.to_string());
                            return;
                        }
                    } else {
                        bound.pending_redraw = None;
                        let write_err = if let Some(conn) = self.connection.as_mut() {
                            encode_refresh_client_size(Some(&window_id), target_size)
                                .map_err(CoreError::from)
                                .and_then(|cmd| conn.write_command(&cmd, PendingCommand::Ignore))
                                .and_then(|()| queue_pane_resync(conn, bound, session_id, true))
                                .err()
                        } else {
                            None
                        };
                        if let Some(err) = write_err {
                            self.mark_disconnected(err.to_string());
                            return;
                        }
                    }
                }
                PendingRedrawStage::CapturePane { .. } => {
                    let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
                        continue;
                    };
                    bound.pending_redraw = None;
                    if bound.exited {
                        continue;
                    }
                    let write_err = if let Some(conn) = self.connection.as_mut() {
                        queue_pane_resync(conn, bound, session_id, true).err()
                    } else {
                        None
                    };
                    if let Some(err) = write_err {
                        self.mark_disconnected(err.to_string());
                        return;
                    }
                }
            }
        }
    }

    /// Coalesces topology-triggered `list-panes -s` requests behind any in-flight poll so bursts emit at most one follow-up.
    fn request_liveness_poll(&mut self) {
        if self.has_in_flight_list_panes() {
            self.pending_liveness_refresh = true;
        } else {
            self.trigger_liveness_poll();
        }
    }

    /// Fires one coalesced follow-up `list-panes -s` when topology events arrived while the previous poll was in flight.
    fn flush_pending_liveness_refresh(&mut self) {
        if self.pending_liveness_refresh
            && self.connection.is_some()
            && !self.has_in_flight_list_panes()
        {
            self.pending_liveness_refresh = false;
            self.trigger_liveness_poll();
        }
    }

    /// Schedules one coalesced `list-panes -s` after the last in-flight spawn finishes so suppressed discoveries catch up.
    fn on_spawning_drained(&mut self) {
        if self.connection.is_some() {
            self.request_liveness_poll();
        }
    }

    /// Extends every active in-flight `PendingSpawn` deadline on forward client command-response progress.
    fn extend_in_flight_spawn_deadlines(&mut self) {
        if self.spawning.is_empty() {
            return;
        }
        let new_deadline = Instant::now() + SPAWN_REPLY_DEADLINE;
        for pending in self.spawning.values_mut() {
            if let Some(deadline) = &mut pending.deadline {
                *deadline = new_deadline;
            }
        }
    }

    /// Fails all unsent `deferred_spawns` with `err` (called when reconnect fails or the worker shuts down).
    fn fail_deferred_spawns(&mut self, err: &CoreError) {
        while let Some(deferred) = self.deferred_spawns.pop_front() {
            self.fail_spawn(deferred.session_id, err);
        }
    }

    fn trigger_liveness_poll(&mut self) {
        self.pending_liveness_refresh = false;
        self.last_liveness_poll = Instant::now();
        let write_err = if let Some(conn) = self.connection.as_mut() {
            conn.write_command(&encode_list_panes(), PendingCommand::ListPanes)
                .err()
        } else {
            None
        };
        if let Some(err) = write_err {
            self.mark_disconnected(err.to_string());
        }
    }

    /// Returns `true` while at least one `list-panes -s` response is already awaiting its `%end` block.
    fn has_in_flight_list_panes(&self) -> bool {
        self.connection.as_ref().is_some_and(|conn| {
            conn.pending_commands
                .iter()
                .any(|pending| matches!(pending, PendingCommand::ListPanes))
        })
    }

    fn time_until_next_liveness_poll(&self) -> Duration {
        let elapsed = self.last_liveness_poll.elapsed();
        self.liveness_backoff
            .current_interval()
            .saturating_sub(elapsed)
    }

    /// Returns the shortest remaining wait across the liveness poll interval, any staged pane redraw timers, and the backlog retry.
    fn time_until_next_timer(&self) -> Duration {
        let now = Instant::now();
        let mut timeout = self
            .spawning
            .values()
            .filter_map(|pending| {
                pending
                    .deadline
                    .map(|deadline| deadline.saturating_duration_since(now))
            })
            .fold(self.time_until_next_liveness_poll(), Duration::min);
        if self
            .sessions_by_id
            .values()
            .any(|bound| !bound.backlog.is_empty())
        {
            timeout = timeout.min(OUTPUT_BACKLOG_RETRY_INTERVAL);
        }
        if !self
            .sessions_by_id
            .values()
            .any(|bound| bound.pending_redraw.is_some())
        {
            return timeout;
        }
        for bound in self.sessions_by_id.values() {
            if let Some(stage) = bound.pending_redraw {
                let at = match stage {
                    PendingRedrawStage::RestoreSize { at }
                    | PendingRedrawStage::CapturePane { at } => at,
                };
                timeout = timeout.min(at.saturating_duration_since(now));
            }
        }
        timeout
    }

    /// Sends one output chunk to `session_id` behind any backlog, parking it while the channel is full.
    /// Drops output while a resync is pending: after a drop it would land on top of the gap, and the resync replays it.
    fn try_send_output_chunk(&mut self, session_id: SessionId, bytes: Vec<u8>) -> bool {
        let Some(bound) = self.sessions_by_id.get_mut(&session_id) else {
            return false;
        };
        if bound.needs_resync {
            return false;
        }
        match bound
            .backlog_bytes
            .checked_add(bytes.len())
            .filter(|&total| total <= MAX_BACKLOGGED_REMOTE_BYTES_PER_SESSION)
        {
            Some(total) => {
                bound.backlog.push_back(bytes);
                bound.backlog_bytes = total;
                bound.flush_backlog()
            }
            None => {
                // shortcut: a flood that outruns the UI by more than the backlog cap still falls back to a `capture-pane` resync; bound `worker_tx` so the ssh reader blocks if that shows up in practice.
                bound.backlog.clear();
                bound.backlog_bytes = 0;
                bound.needs_resync = true;
                false
            }
        }
    }

    /// Retries every pane backlog; returns whether any chunk reached the UI.
    fn flush_output_backlogs(&mut self) -> bool {
        self.sessions_by_id
            .values_mut()
            .fold(false, |sent, bound| bound.flush_backlog() | sent)
    }

    fn emit_output(&mut self, session_id: SessionId, bytes: Vec<u8>) {
        if self.try_send_output_chunk(session_id, bytes) {
            self.signal_wakeup();
        }
    }

    fn emit_lifecycle(&self, event: SessionOutputEvent) {
        let _ = self.lifecycle_tx.send(event);
        self.signal_wakeup();
    }

    /// Forgets a Session whose spawn failed and reports `err` as its `SessionOutputEvent::Error`, unless the user
    /// already closed it (the backend dropped it from `known_sessions` on close).
    fn fail_spawn(&mut self, session_id: SessionId, err: &CoreError) {
        let err_message = err.to_string();
        owo_mux_core::log_session_error(
            "remote_tmux::fail_spawn",
            Some(session_id),
            Some(self.host_config.id.as_str()),
            &err_message,
        );
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            "remote_tmux",
            None,
            None,
            &format!(
                "owo-mux remote tmux ({}) fail_spawn: session_id={} err={err}",
                self.host_config.id,
                session_id.raw()
            ),
        );
        self.spawning.remove(&session_id);
        let was_open = match self.known_sessions.lock() {
            Ok(mut sessions) => sessions.remove(&session_id),
            Err(poisoned) => poisoned.into_inner().remove(&session_id),
        };
        if was_open {
            self.emit_lifecycle(SessionOutputEvent::Error {
                session_id,
                message: err.to_string(),
            });
        }
    }

    /// Treats an active `new-window` reply past `SPAWN_REPLY_DEADLINE` without forward progress as a stalled stream.
    fn expire_stalled_spawns(&mut self) {
        let now = Instant::now();
        if self
            .spawning
            .values()
            .any(|pending| pending.deadline.is_some_and(|deadline| now >= deadline))
        {
            self.mark_disconnected(format!(
                "tmux did not answer new-window within {SPAWN_REPLY_DEADLINE:?}"
            ));
        }
    }

    fn set_status(&self, new_status: RemoteConnectionStatus) {
        let changed = if let Ok(mut guard) = self.status.lock() {
            if *guard != new_status {
                *guard = new_status;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.signal_wakeup();
        }
    }
}

/// Inserts or refreshes `pane` inside `panes`, matching by `(host_id, pane_id)` (`RULE-027`).
///
/// Returns `true` when `pane` was inserted or replaced a differing snapshot.
pub(crate) fn upsert_discovered_pane(
    panes: &mut Vec<DiscoveredRemotePane>,
    pane: DiscoveredRemotePane,
) -> bool {
    if let Some(existing) = panes
        .iter_mut()
        .find(|entry| entry.host_id == pane.host_id && entry.pane.pane_id == pane.pane.pane_id)
    {
        if *existing == pane {
            return false;
        }
        *existing = pane;
        true
    } else {
        panes.push(pane);
        true
    }
}

/// Atomically pipelines a `TmuxPaneModes` query immediately before `capture-pane` for one pane resync.
fn queue_pane_resync(
    conn: &mut ActiveConnection,
    bound: &mut BoundPane,
    session_id: SessionId,
    clear_first: bool,
) -> Result<(), CoreError> {
    let modes_cmd = encode_pane_modes_query(&bound.pane_id).map_err(CoreError::from)?;
    let capture_cmd = encode_capture_pane(&bound.pane_id).map_err(CoreError::from)?;
    let mut combined = String::with_capacity(modes_cmd.len() + capture_cmd.len());
    combined.push_str(&modes_cmd);
    combined.push_str(&capture_cmd);
    conn.write_raw(&combined)?;
    conn.pending_commands
        .push_back(PendingCommand::PaneModes { session_id });
    conn.pending_commands
        .push_back(PendingCommand::CapturePane {
            session_id,
            clear_first,
        });
    bound.passthrough.clear();
    bound.pending_capture_syncs = bound.pending_capture_syncs.saturating_add(1);
    Ok(())
}

/// Formats captured `tmux` pane lines into a VT replay byte stream, applying optional `TmuxPaneModes`
/// to restore alternate-screen state, terminal modes, and cursor position cleanly.
fn format_capture_pane_replay(
    lines: &[String],
    clear_first: bool,
    modes: Option<TmuxPaneModes>,
) -> Vec<u8> {
    let alternate_on = modes.and_then(|m| m.alternate_on);
    let preserve_scrollback_viewport = alternate_on != Some(true)
        && modes
            .and_then(|m| m.pane_height)
            .is_some_and(|height| height > 0 && lines.len() > usize::from(height));

    let mut end = lines.len();
    if !preserve_scrollback_viewport {
        while end > 0 && lines[end - 1].is_empty() {
            end -= 1;
        }
    }

    let prefix: &[u8] = if alternate_on == Some(true) {
        TERMINAL_ALT_SCREEN_RESYNC_PREFIX
    } else if clear_first {
        if alternate_on == Some(false) {
            TERMINAL_NORMAL_SCREEN_RESYNC_PREFIX
        } else {
            TERMINAL_FULL_RESYNC_PREFIX
        }
    } else {
        b""
    };

    let mut output = Vec::new();
    output.extend_from_slice(prefix);
    for (idx, line) in lines[..end].iter().enumerate() {
        output.extend_from_slice(line.as_bytes());
        if idx + 1 < end {
            output.extend_from_slice(b"\r\n");
        }
    }
    if let Some(modes) = modes {
        modes.append_restore_modes_vt(&mut output);
    }
    output
}

/// Local Host `SessionBackend` selecting persistent local `tmux -C` when available or `portable-pty` fallback.
#[allow(clippy::large_enum_variant)]
pub enum LocalSessionBackend {
    /// Dedicated isolated local `tmux -C` server (`owo-mux-local`) surviving app restarts and updates.
    Tmux(RemoteTmuxSessionBackend),
    /// Ephemeral local `portable-pty` fallback used when `tmux` is unavailable, `< 3.2`, fails to start, or disabled.
    Pty(LocalPtySessionBackend),
}

impl LocalSessionBackend {
    /// Constructs the local backend from `config`, logging a warning and falling back to `Pty` if local `tmux` is unavailable.
    pub fn from_config(config: &LocalHostConfig) -> Self {
        Self::from_config_inner(config, None, true, default_scrubbed_env_vars())
    }

    /// Constructs the local backend from `config` wired to `wakeup_signal` and an explicit parent env scrub list.
    pub fn from_config_with_wakeup_bootstrap_and_scrub_env(
        config: &LocalHostConfig,
        wakeup_signal: WakeupSignal,
        bootstrap_if_missing: bool,
        scrubbed_env_vars: Vec<String>,
    ) -> Self {
        Self::from_config_inner(
            config,
            Some(wakeup_signal),
            bootstrap_if_missing,
            scrubbed_env_vars,
        )
    }

    /// Resolves persistent local `tmux -C` when configured and available, falling back to ephemeral local PTY otherwise.
    fn from_config_inner(
        config: &LocalHostConfig,
        wakeup_signal: Option<WakeupSignal>,
        bootstrap_if_missing: bool,
        scrubbed_env_vars: Vec<String>,
    ) -> Self {
        if !config.persistent_tmux {
            return Self::Pty(LocalPtySessionBackend::with_wakeup_and_scrub_env(
                wakeup_signal,
                scrubbed_env_vars,
            ));
        }
        let tmux_result = RemoteTmuxSessionBackend::new_local_inner(
            config,
            wakeup_signal.clone(),
            bootstrap_if_missing,
            scrubbed_env_vars.clone(),
        );
        match tmux_result {
            Ok(backend) => Self::Tmux(backend),
            Err(err) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "remote_tmux",
                    None,
                    None,
                    &format!(
                        "owo-mux persistent local tmux unavailable ({err}); falling back to ephemeral local PTY"
                    ),
                );
                Self::Pty(LocalPtySessionBackend::with_wakeup_and_scrub_env(
                    wakeup_signal,
                    scrubbed_env_vars,
                ))
            }
        }
    }

    /// Returns `true` when local Sessions are backed by persistent local `tmux -C`.
    pub fn is_tmux(&self) -> bool {
        matches!(self, Self::Tmux(_))
    }

    /// Returns the local `tmux` pane identifier bound to `session_id`, or `None` when using `Pty`.
    pub fn session_tmux_pane_id(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Tmux(backend) => backend.session_tmux_pane_id(session_id),
            Self::Pty(_) => None,
        }
    }

    /// Returns the latest `DiscoveredRemotePane` snapshot and `adopted` flag for `session_id`, or `None` for ephemeral PTY.
    pub fn session_pane_info(&self, session_id: SessionId) -> Option<(DiscoveredRemotePane, bool)> {
        match self {
            Self::Tmux(backend) => backend.session_pane_info(session_id),
            Self::Pty(_) => None,
        }
    }

    /// Returns a live snapshot callback yielding all active local PTY / `tmux` pane PIDs owned by OwO Mux.
    pub fn active_pty_pids_provider(&self) -> PtyPidProvider {
        match self {
            Self::Tmux(backend) => backend.active_pane_pids_provider(),
            Self::Pty(backend) => backend.active_pty_pids_provider(),
        }
    }

    /// Returns a live snapshot callback yielding active local PTY / `tmux` pane PIDs and their
    /// attached `SessionId` ownership mappings for fail-closed peer-session auth.
    pub fn active_pty_sessions_provider(&self) -> PtySessionPidProvider {
        match self {
            Self::Tmux(backend) => backend.active_pane_sessions_provider(),
            Self::Pty(backend) => backend.active_pty_sessions_provider(),
        }
    }

    /// Initiates FIFO shutdown on the local `tmux -C` backend when active.
    pub(crate) fn begin_shutdown_tmux(&self) {
        if let Self::Tmux(backend) = self {
            backend.begin_shutdown();
        }
    }

    /// Completes shutdown and joins the local `tmux -C` worker when active.
    pub(crate) fn finish_shutdown_tmux(&mut self) {
        if let Self::Tmux(backend) = self {
            backend.finish_shutdown();
        }
    }
}

impl SessionBackend for LocalSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.spawn_session(config),
            Self::Pty(backend) => backend.spawn_session(config),
        }
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.write_input(session_id, bytes),
            Self::Pty(backend) => backend.write_input(session_id, bytes),
        }
    }

    fn write_terminal_reply(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.write_terminal_reply(session_id, bytes),
            Self::Pty(backend) => backend.write_terminal_reply(session_id, bytes),
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.resize_session(session_id, size),
            Self::Pty(backend) => backend.resize_session(session_id, size),
        }
    }

    fn force_redraw_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.force_redraw_session(session_id, size),
            Self::Pty(backend) => backend.force_redraw_session(session_id, size),
        }
    }

    fn refresh_metadata(&mut self) {
        match self {
            Self::Tmux(backend) => backend.refresh_metadata(),
            Self::Pty(backend) => backend.refresh_metadata(),
        }
    }

    fn mark_force_kill_on_close(&mut self, session_id: SessionId) {
        match self {
            Self::Tmux(backend) => backend.mark_force_kill_on_close(session_id),
            Self::Pty(backend) => backend.mark_force_kill_on_close(session_id),
        }
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        match self {
            Self::Tmux(backend) => backend.close_session(session_id),
            Self::Pty(backend) => backend.close_session(session_id),
        }
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        match self {
            Self::Tmux(backend) => backend.poll_events(),
            Self::Pty(backend) => backend.poll_events(),
        }
    }

    fn poll_events_prioritized(
        &mut self,
        active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        match self {
            Self::Tmux(backend) => backend.poll_events_prioritized(active_session),
            Self::Pty(backend) => backend.poll_events_prioritized(active_session),
        }
    }

    fn poll_events_prioritized_with_secondary(
        &mut self,
        active_session: Option<SessionId>,
        secondary_active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        match self {
            Self::Tmux(backend) => backend
                .poll_events_prioritized_with_secondary(active_session, secondary_active_session),
            Self::Pty(backend) => backend
                .poll_events_prioritized_with_secondary(active_session, secondary_active_session),
        }
    }

    fn notify_osc7_working_directory(
        &mut self,
        session_id: SessionId,
        working_directory: &str,
        now_ms: u64,
    ) {
        match self {
            Self::Tmux(backend) => {
                backend.notify_osc7_working_directory(session_id, working_directory, now_ms)
            }
            Self::Pty(backend) => {
                backend.notify_osc7_working_directory(session_id, working_directory, now_ms)
            }
        }
    }

    fn tracks_metadata_dirty(&self) -> bool {
        match self {
            Self::Tmux(backend) => backend.tracks_metadata_dirty(),
            Self::Pty(backend) => backend.tracks_metadata_dirty(),
        }
    }

    fn take_metadata_dirty(&mut self) -> bool {
        match self {
            Self::Tmux(backend) => backend.take_metadata_dirty(),
            Self::Pty(backend) => backend.take_metadata_dirty(),
        }
    }

    fn session_metadata_snapshot(&self, session_id: SessionId) -> SessionMetadataSnapshot {
        match self {
            Self::Tmux(backend) => backend.session_metadata_snapshot(session_id),
            Self::Pty(backend) => backend.session_metadata_snapshot(session_id),
        }
    }

    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        match self {
            Self::Tmux(backend) => backend.session_liveness(session_id),
            Self::Pty(backend) => backend.session_liveness(session_id),
        }
    }

    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Tmux(backend) => backend.session_working_directory(session_id),
            Self::Pty(backend) => backend.session_working_directory(session_id),
        }
    }

    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Tmux(backend) => backend.session_foreground_command(session_id),
            Self::Pty(backend) => backend.session_foreground_command(session_id),
        }
    }

    fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Tmux(backend) => backend.session_pane_title(session_id),
            Self::Pty(backend) => backend.session_pane_title(session_id),
        }
    }
}

/// Composes the local backend (persistent local `tmux -C` or macOS PTY fallback) with zero or more
/// remote SSH `tmux -C` backends behind the unchanged `SessionBackend` trait.
pub struct MultiHostSessionBackend {
    local_host_id: HostId,
    local: LocalSessionBackend,
    remotes: BTreeMap<HostId, RemoteTmuxSessionBackend>,
    session_hosts: HashMap<SessionId, HostId>,
}

impl MultiHostSessionBackend {
    /// Creates a multi-host Session router anchored on `local_host_id` using an ephemeral local PTY backend.
    pub fn new(local_host_id: HostId, local: LocalPtySessionBackend) -> Self {
        Self::with_local_backend(local_host_id, LocalSessionBackend::Pty(local))
    }

    /// Creates a multi-host Session router anchored on `local_host_id` with an explicit `LocalSessionBackend`.
    pub fn with_local_backend(local_host_id: HostId, local: LocalSessionBackend) -> Self {
        Self {
            local_host_id,
            local,
            remotes: BTreeMap::new(),
            session_hosts: HashMap::new(),
        }
    }

    /// Returns `true` when the local Host is backed by a persistent local `tmux -C` server.
    pub fn uses_local_tmux(&self) -> bool {
        self.local.is_tmux()
    }

    /// Returns a live snapshot callback yielding all active local PTY / `tmux` pane PIDs owned by OwO Mux.
    pub fn active_pty_pids_provider(&self) -> PtyPidProvider {
        self.local.active_pty_pids_provider()
    }

    /// Returns a live snapshot callback yielding active local PTY / `tmux` pane PIDs and owning `SessionId`s.
    pub fn active_pty_sessions_provider(&self) -> PtySessionPidProvider {
        self.local.active_pty_sessions_provider()
    }

    /// Registers a remote SSH `tmux` backend for `host_id`.
    pub fn add_remote_host(&mut self, host_id: HostId, backend: RemoteTmuxSessionBackend) {
        self.remotes.insert(host_id, backend);
    }

    /// Removes and returns the remote SSH `tmux` backend for `host_id`, pruning its tracked session routes
    /// so the caller can cleanly detach the worker off the UI thread without killing remote `tmux` panes.
    pub fn remove_remote_host(&mut self, host_id: &HostId) -> Option<RemoteTmuxSessionBackend> {
        let removed = self.remotes.remove(host_id)?;
        self.session_hosts.retain(|_, owner| owner != host_id);
        Some(removed)
    }

    /// Idempotently detaches all local and remote `tmux -C` clients in parallel so sessions survive app exit without serializing timeouts.
    pub fn shutdown_all_tmux_clients(&mut self) {
        self.local.begin_shutdown_tmux();
        for remote in self.remotes.values() {
            remote.begin_shutdown();
        }
        self.local.finish_shutdown_tmux();
        for remote in self.remotes.values_mut() {
            remote.finish_shutdown();
        }
    }

    /// Drains newly discovered `tmux` panes across persistent local `tmux` and all remote Hosts deterministically.
    pub fn drain_discovered_panes(&mut self) -> Vec<DiscoveredRemotePane> {
        let mut discovered = Vec::new();
        if let LocalSessionBackend::Tmux(local_tmux) = &mut self.local {
            discovered.extend(local_tmux.drain_discovered_panes());
        }
        for remote in self.remotes.values_mut() {
            discovered.extend(remote.drain_discovered_panes());
        }
        discovered
    }

    /// Binds a local `SessionId` to a discovered local or remote `tmux` pane on its owning Host.
    pub fn adopt_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        if discovered.host_id == self.local_host_id {
            match &mut self.local {
                LocalSessionBackend::Tmux(local_tmux) => {
                    local_tmux.adopt_pane(session_id, discovered, size)?;
                }
                LocalSessionBackend::Pty(_) => {
                    return Err(CoreError::backend(
                        "adopt local tmux pane",
                        "local host is not using persistent tmux backend",
                    ));
                }
            }
        } else {
            let remote = self
                .remotes
                .get_mut(&discovered.host_id)
                .ok_or_else(|| CoreError::UnknownHost(discovered.host_id.clone()))?;
            remote.adopt_pane(session_id, discovered, size)?;
        }
        self.session_hosts
            .insert(session_id, discovered.host_id.clone());
        Ok(())
    }

    /// Binds a local `SessionId` to a discovered remote `tmux` pane on its owning Host.
    pub fn adopt_remote_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        self.adopt_pane(session_id, discovered, size)
    }

    /// Returns the `tmux` pane identifier (for example `%3`) bound to `session_id`, or `None` for ephemeral PTY Sessions.
    pub fn session_tmux_pane_id(&self, session_id: SessionId) -> Option<String> {
        let host_id = self.session_hosts.get(&session_id)?;
        if host_id == &self.local_host_id {
            self.local.session_tmux_pane_id(session_id)
        } else {
            self.remotes.get(host_id)?.session_tmux_pane_id(session_id)
        }
    }

    /// Returns the latest `DiscoveredRemotePane` snapshot and `adopted` flag for `session_id`, if backed by `tmux`.
    pub fn session_pane_info(&self, session_id: SessionId) -> Option<(DiscoveredRemotePane, bool)> {
        let host_id = self.session_hosts.get(&session_id)?;
        if host_id == &self.local_host_id {
            self.local.session_pane_info(session_id)
        } else {
            self.remotes.get(host_id)?.session_pane_info(session_id)
        }
    }

    /// Returns the echo latency of `session_id` when it lives on a remote SSH Host; local Sessions return `None`.
    pub fn echo_latency(&self, session_id: SessionId) -> Option<EchoLatencySummary> {
        self.remotes
            .get(self.session_hosts.get(&session_id)?)?
            .echo_latency(session_id)
    }

    /// Returns `true` when at least one registered remote SSH Host has `adopt_existing_sessions` enabled.
    pub fn has_adopting_remote_hosts(&self) -> bool {
        self.remotes
            .values()
            .any(RemoteTmuxSessionBackend::adopts_existing_sessions)
    }

    /// Returns all currently live, unattached `tmux` panes across all registered remote Hosts.
    pub fn remote_unattached_live_panes(&self) -> Vec<DiscoveredRemotePane> {
        let mut panes = Vec::new();
        for remote in self.remotes.values() {
            panes.extend(remote.unattached_live_panes());
        }
        panes
    }

    /// Returns `true` if any remote Host's unattached live pane snapshot changed since the last check.
    pub fn take_remote_unattached_dirty(&self) -> bool {
        let mut dirty = false;
        for remote in self.remotes.values() {
            dirty |= remote.take_unattached_dirty();
        }
        dirty
    }

    /// Returns `true` once every configured `tmux` Host has either completed initial pane adoption
    /// or settled into a disconnected/reconnecting state after repeated connection failures.
    pub fn are_all_tmux_hosts_settled(&self, adopted_synced_hosts: &HashSet<HostId>) -> bool {
        self.configured_tmux_host_ids().iter().all(|host_id| {
            if adopted_synced_hosts.contains(host_id) {
                return true;
            }
            if host_id == &self.local_host_id {
                return false;
            }
            match self.remote_connection_status(host_id) {
                Some(RemoteConnectionStatus::Disconnected) => true,
                Some(RemoteConnectionStatus::Reconnecting { attempt, .. }) => {
                    attempt >= MIN_RECONNECT_ATTEMPTS_FOR_FALLBACK
                }
                _ => false,
            }
        })
    }

    /// Returns all configured `tmux`-backed Host identifiers (local when persistent `tmux` is active, plus all remote Hosts).
    pub fn configured_tmux_host_ids(&self) -> Vec<HostId> {
        let mut configured = Vec::new();
        if self.uses_local_tmux() {
            configured.push(self.local_host_id.clone());
        }
        configured.extend(self.remotes.keys().cloned());
        configured
    }

    /// Returns all `tmux`-backed Host identifiers (local and remote) that have completed at least one `list-panes` sync.
    pub fn synced_tmux_host_ids(&self) -> Vec<HostId> {
        let mut synced = Vec::new();
        if let LocalSessionBackend::Tmux(local_tmux) = &self.local
            && local_tmux.has_completed_initial_sync()
        {
            synced.push(self.local_host_id.clone());
        }
        synced.extend(self.synced_remote_host_ids());
        synced
    }

    /// Returns remote Host identifiers that have completed at least one `list-panes` reconciliation pass.
    pub fn synced_remote_host_ids(&self) -> Vec<HostId> {
        self.remotes
            .iter()
            .filter(|(_, remote)| remote.has_completed_initial_sync())
            .map(|(host_id, _)| host_id.clone())
            .collect()
    }

    /// Returns the live connection status for remote Host `host_id`, or `None` for local or unregistered Hosts.
    pub fn remote_connection_status(&self, host_id: &HostId) -> Option<RemoteConnectionStatus> {
        self.remotes
            .get(host_id)
            .map(RemoteTmuxSessionBackend::connection_status)
    }
    fn backend_for_host(&self, host_id: &HostId) -> Option<&dyn SessionBackend> {
        if host_id == &self.local_host_id {
            Some(&self.local)
        } else {
            self.remotes
                .get(host_id)
                .map(|remote| remote as &dyn SessionBackend)
        }
    }

    fn backend_for_host_mut(
        &mut self,
        host_id: &HostId,
    ) -> Result<&mut dyn SessionBackend, CoreError> {
        if host_id == &self.local_host_id {
            Ok(&mut self.local)
        } else {
            self.remotes
                .get_mut(host_id)
                .map(|remote| remote as &mut dyn SessionBackend)
                .ok_or_else(|| CoreError::UnknownHost(host_id.clone()))
        }
    }
}

impl SessionBackend for MultiHostSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        let session_id = config.session_id;
        let host_id = config.host_id.clone();
        self.backend_for_host_mut(&host_id)?.spawn_session(config)?;
        self.session_hosts.insert(session_id, host_id);
        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        self.backend_for_host_mut(&host_id)?
            .write_input(session_id, bytes)
    }

    fn write_terminal_reply(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        self.backend_for_host_mut(&host_id)?
            .write_terminal_reply(session_id, bytes)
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
        self.backend_for_host_mut(&host_id)?
            .resize_session(session_id, size)
    }

    fn force_redraw_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        self.backend_for_host_mut(&host_id)?
            .force_redraw_session(session_id, size)
    }

    fn refresh_metadata(&mut self) {
        self.local.refresh_metadata();
        for remote in self.remotes.values_mut() {
            remote.refresh_metadata();
        }
    }

    fn mark_force_kill_on_close(&mut self, session_id: SessionId) {
        if let Some(host_id) = self.session_hosts.get(&session_id).cloned()
            && let Ok(backend) = self.backend_for_host_mut(&host_id)
        {
            backend.mark_force_kill_on_close(session_id);
        }
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let host_id = self
            .session_hosts
            .get(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?
            .clone();
        // Close on the owning backend BEFORE removing from `session_hosts` (PROG-064).
        match self
            .backend_for_host_mut(&host_id)?
            .close_session(session_id)
        {
            Ok(()) | Err(CoreError::UnknownSession(_)) => {
                self.session_hosts.remove(&session_id);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized(None)
    }

    fn poll_events_prioritized(
        &mut self,
        active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized_with_secondary(active_session, None)
    }

    fn poll_events_prioritized_with_secondary(
        &mut self,
        active_session: Option<SessionId>,
        secondary_active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        let active_remote_host = active_session
            .and_then(|id| self.session_hosts.get(&id))
            .filter(|host_id| *host_id != &self.local_host_id)
            .cloned();
        let local_secondary = secondary_active_session.filter(|id| {
            self.session_hosts
                .get(id)
                .is_none_or(|host_id| host_id == &self.local_host_id)
        });

        let mut events = Vec::new();
        if let Some(active_host) = active_remote_host.as_ref() {
            if let Some(remote) = self.remotes.get_mut(active_host) {
                events.extend(remote.poll_events_prioritized(active_session));
            }
            events.extend(
                self.local
                    .poll_events_prioritized_with_secondary(None, local_secondary),
            );
            for (host_id, remote) in &mut self.remotes {
                if host_id != active_host {
                    events.extend(remote.poll_events_prioritized(None));
                }
            }
        } else {
            events.extend(
                self.local
                    .poll_events_prioritized_with_secondary(active_session, local_secondary),
            );
            for remote in self.remotes.values_mut() {
                events.extend(remote.poll_events_prioritized(None));
            }
        }
        events
    }

    fn notify_osc7_working_directory(
        &mut self,
        session_id: SessionId,
        working_directory: &str,
        now_ms: u64,
    ) {
        if let Some(host_id) = self.session_hosts.get(&session_id).cloned()
            && let Ok(backend) = self.backend_for_host_mut(&host_id)
        {
            backend.notify_osc7_working_directory(session_id, working_directory, now_ms);
        }
    }

    fn tracks_metadata_dirty(&self) -> bool {
        self.local.tracks_metadata_dirty()
            && self
                .remotes
                .values()
                .all(SessionBackend::tracks_metadata_dirty)
    }

    fn take_metadata_dirty(&mut self) -> bool {
        let mut dirty = self.local.take_metadata_dirty();
        for remote in self.remotes.values_mut() {
            dirty |= remote.take_metadata_dirty();
        }
        dirty
    }

    fn session_metadata_snapshot(&self, session_id: SessionId) -> SessionMetadataSnapshot {
        self.session_hosts
            .get(&session_id)
            .and_then(|host_id| self.backend_for_host(host_id))
            .map(|backend| backend.session_metadata_snapshot(session_id))
            .unwrap_or_default()
    }

    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        let host_id = self.session_hosts.get(&session_id)?;
        self.backend_for_host(host_id)?.session_liveness(session_id)
    }

    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        let host_id = self.session_hosts.get(&session_id)?;
        self.backend_for_host(host_id)?
            .session_working_directory(session_id)
    }

    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        let host_id = self.session_hosts.get(&session_id)?;
        self.backend_for_host(host_id)?
            .session_foreground_command(session_id)
    }

    fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
        let host_id = self.session_hosts.get(&session_id)?;
        self.backend_for_host(host_id)?
            .session_pane_title(session_id)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, Read, Write};
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use owo_mux_core::{
        CoreError, HostId, RemoteHostConfig, SessionBackend, SessionId, SessionOutputEvent,
        SessionSpawnConfig, TerminalSize, TmuxPaneInfo,
    };

    use super::{
        AdaptiveLivenessPollBackoff, DiscoveredRemotePane, MAX_COALESCED_WORKER_OUTPUT_BYTES,
        MAX_QUEUED_WORKER_COMMANDS, MAX_REMOTE_OUTPUT_BYTES_PER_POLL, RemoteConnectionStatus,
        RemoteTmuxOptions, RemoteTmuxSessionBackend, TmuxTransport, TmuxTransportConnection,
        release_command_slot, try_reserve_command_slot,
    };

    #[test]
    fn drain_remote_channel_splits_ten_mib_burst_across_budgeted_polls_in_order()
    -> Result<(), CoreError> {
        let session_id = SessionId::new(9);
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let burst: Vec<u8> = (0..=250u8).cycle().take(10 * 1024 * 1024).collect();
        for chunk in burst.chunks(MAX_COALESCED_WORKER_OUTPUT_BYTES) {
            tx.send(chunk.to_vec())
                .map_err(|err| CoreError::backend("send burst chunk", err.to_string()))?;
        }

        let mut received = Vec::new();
        let mut polls = 0usize;
        loop {
            let mut events = Vec::new();
            let (_, drained_bytes, hit_cap) = RemoteTmuxSessionBackend::drain_remote_channel(
                session_id,
                &rx,
                usize::MAX,
                MAX_REMOTE_OUTPUT_BYTES_PER_POLL,
                &mut events,
            );
            if drained_bytes == 0 {
                break;
            }
            polls += 1;
            assert!(drained_bytes <= MAX_REMOTE_OUTPUT_BYTES_PER_POLL);
            for event in events {
                if let owo_mux_core::SessionOutputEvent::Output { bytes, .. } = event {
                    received.extend_from_slice(&bytes);
                }
            }
            if received.len() < burst.len() {
                assert!(
                    hit_cap,
                    "a capped poll must report hit_cap so the wakeup re-arms"
                );
            }
        }

        assert!(
            received == burst,
            "burst bytes must arrive complete and in order"
        );
        assert_eq!(
            polls,
            burst.len().div_ceil(MAX_REMOTE_OUTPUT_BYTES_PER_POLL)
        );
        Ok(())
    }

    /// Channel pair used to deterministically pause and release `UnitChannelWriter`.
    type WriteGateSlot = Arc<Mutex<Option<(Sender<()>, Receiver<()>)>>>;

    /// Minimal channel-backed `Read` stream for unit-testing `RemoteTmuxSessionBackend` internals.
    struct UnitChannelReader {
        rx: Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for UnitChannelReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                match self.rx.recv() {
                    Ok(chunk) if !chunk.is_empty() => self.buf.extend(chunk),
                    Ok(_) | Err(_) => return Ok(0),
                }
            }
            let mut written = 0usize;
            while written < out.len() {
                match self.buf.pop_front() {
                    Some(byte) => {
                        out[written] = byte;
                        written += 1;
                    }
                    None => break,
                }
            }
            Ok(written)
        }
    }

    /// Instrumented channel-backed `Write` stream splitting stdin commands on `\n` and counting `write`/`flush` calls.
    struct UnitChannelWriter {
        tx: Sender<String>,
        pending: Vec<u8>,
        write_calls: Arc<AtomicUsize>,
        flush_calls: Arc<AtomicUsize>,
        gate: WriteGateSlot,
    }

    impl Write for UnitChannelWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let maybe_gate = self
                .gate
                .lock()
                .map_err(|_| io::Error::other("write gate mutex poisoned"))?
                .take();
            if let Some((entered_tx, release_rx)) = maybe_gate {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            }
            self.write_calls.fetch_add(1, Ordering::SeqCst);
            self.pending.extend_from_slice(buf);
            while let Some(nl) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=nl).collect();
                if self
                    .tx
                    .send(String::from_utf8_lossy(&line).into_owned())
                    .is_err()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "unit test receiver closed",
                    ));
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flush_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Single-shot transport returning one scripted connection.
    struct UnitOneShotTransport(Option<TmuxTransportConnection>);

    impl TmuxTransport for UnitOneShotTransport {
        fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
            self.0
                .take()
                .ok_or_else(|| CoreError::backend("unit transport", "exhausted"))
        }
    }

    /// Sends raw wire bytes into `tx` while propagating channel closure as `CoreError` (`RULE-025`).
    fn send_unit_wire(tx: &Sender<Vec<u8>>, bytes: &[u8]) -> Result<(), CoreError> {
        tx.send(bytes.to_vec())
            .map_err(|err| CoreError::backend("unit test send wire", err.to_string()))
    }

    /// Adopted test fixture exposing backend, wire channels, and writer instrumentation.
    struct UnitBackendHarness {
        backend: RemoteTmuxSessionBackend,
        server_out_tx: Sender<Vec<u8>>,
        client_in_rx: Receiver<String>,
        session_ids: Vec<SessionId>,
        write_calls: Arc<AtomicUsize>,
        flush_calls: Arc<AtomicUsize>,
        gate: WriteGateSlot,
    }

    /// Builds a connected `RemoteTmuxSessionBackend` with `pane_count` adopted panes (`%0`, `%1`, ...) and a default 30 s poll interval.
    fn setup_unit_backend_with_panes(pane_count: usize) -> Result<UnitBackendHarness, CoreError> {
        setup_unit_backend_with_panes_and_poll(pane_count, Duration::from_secs(30))
    }

    /// Builds a connected `RemoteTmuxSessionBackend` with `pane_count` adopted panes and explicit base `liveness_poll_interval`.
    /// Waits for the initial reconcile pass, or it can overwrite state a test seeds right after setup, then drains the
    /// three commands each adopt sends (resize, `PaneModes` query, `capture-pane`), answering any `list-panes` poll
    /// that lands in between with the pane listing, since a short poll interval can fire mid-adopt.
    fn setup_unit_backend_with_panes_and_poll(
        pane_count: usize,
        liveness_poll_interval: Duration,
    ) -> Result<UnitBackendHarness, CoreError> {
        let (server_out_tx, server_out_rx) = mpsc::channel();
        let (client_in_tx, client_in_rx) = mpsc::channel();
        let shutdown_tx = server_out_tx.clone();
        let write_calls = Arc::new(AtomicUsize::new(0));
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let gate: WriteGateSlot = Arc::new(Mutex::new(None));
        let transport = UnitOneShotTransport(Some(TmuxTransportConnection {
            stdin: Box::new(UnitChannelWriter {
                tx: client_in_tx,
                pending: Vec::new(),
                write_calls: Arc::clone(&write_calls),
                flush_calls: Arc::clone(&flush_calls),
                gate: Arc::clone(&gate),
            }),
            stdout: Box::new(UnitChannelReader {
                rx: server_out_rx,
                buf: VecDeque::new(),
            }),
            shutdown: Box::new(move || {
                let _ = shutdown_tx.send(Vec::new());
            }),
        }));

        let config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let mut backend = RemoteTmuxSessionBackend::with_transport(
            config,
            transport,
            Duration::from_millis(25),
            liveness_poll_interval,
        )?;

        send_unit_wire(&server_out_tx, b"%begin 1 1 0\n%end 1 1 0\n")?;
        let _ = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        send_unit_wire(&server_out_tx, b"%begin 1 2 1\n%end 1 2 1\n")?;
        let _ = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;

        let pane_rows: String = (0..pane_count)
            .map(|idx| {
                format!(
                    "$0\twork\t@{idx}\tzsh\t%{idx}\t/workspace\t0\t\t\t{}\tzsh\n",
                    100 + idx
                )
            })
            .collect();
        send_unit_wire(
            &server_out_tx,
            format!("%begin 1 3 1\n{pane_rows}%end 1 3 1\n").as_bytes(),
        )?;

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut discovered = Vec::new();
        while Instant::now() < deadline
            && (discovered.len() < pane_count || !backend.has_completed_initial_sync())
        {
            discovered.extend(backend.drain_discovered_panes());
            if discovered.len() < pane_count || !backend.has_completed_initial_sync() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(discovered.len(), pane_count);
        assert!(backend.has_completed_initial_sync());

        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut session_ids = Vec::with_capacity(pane_count);
        let mut seq = 4_u64;
        for (idx, pane) in discovered.iter().enumerate() {
            let sid = SessionId::new((idx + 1) as u64);
            backend.adopt_pane(sid, pane, size)?;
            let mut adopt_commands = 0;
            while adopt_commands < 3 {
                let cmd = client_in_rx
                    .recv_timeout(Duration::from_secs(2))
                    .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
                let body = if cmd.starts_with("list-panes ") {
                    pane_rows.as_str()
                } else {
                    adopt_commands += 1;
                    ""
                };
                send_unit_wire(
                    &server_out_tx,
                    format!("%begin 1 {seq} 1\n{body}%end 1 {seq} 1\n").as_bytes(),
                )?;
                seq += 1;
            }
            session_ids.push(sid);
        }

        Ok(UnitBackendHarness {
            backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            write_calls,
            flush_calls,
            gate,
        })
    }

    /// Builds the spawn config for a new remote Session `session_id` on the unit harness Host.
    fn unit_spawn_config(session_id: SessionId) -> Result<SessionSpawnConfig, CoreError> {
        Ok(SessionSpawnConfig {
            session_id,
            host_id: HostId::new("devbox"),
            title: Some("new".into()),
            program: None,
            args: Vec::new(),
            working_directory: None,
            initial_size: TerminalSize::new(80, 24, 8, 16)?,
            extra_env: Default::default(),
        })
    }

    /// Answers every client command with an empty OK block until one starts with `prefix`, returning it.
    fn answer_until(
        harness: &UnitBackendHarness,
        prefix: &str,
        seq: &mut u64,
    ) -> Result<String, CoreError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let cmd = harness
                .client_in_rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
            send_unit_wire(
                &harness.server_out_tx,
                format!("%begin 1 {seq} 1\n%end 1 {seq} 1\n").as_bytes(),
            )?;
            *seq += 1;
            if cmd.starts_with(prefix) {
                return Ok(cmd);
            }
        }
        Err(CoreError::backend(
            "unit test",
            format!("no {prefix:?} command"),
        ))
    }

    /// Reads the `new-window` command and answers it with pane `%9` in window `@9`.
    fn answer_new_window(harness: &UnitBackendHarness, seq: &mut u64) -> Result<(), CoreError> {
        let cmd = harness
            .client_in_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(cmd.starts_with("new-window "), "got {cmd:?}");
        send_unit_wire(
            &harness.server_out_tx,
            format!("%begin 1 {seq} 1\n$0\twork\t@9\tzsh\t%9\t/workspace\t0\t\t\t909\tzsh\n%end 1 {seq} 1\n")
                .as_bytes(),
        )?;
        *seq += 1;
        Ok(())
    }

    #[test]
    fn spawn_returns_before_new_window_reply_and_replays_early_input_after_bind()
    -> Result<(), CoreError> {
        let mut harness = setup_unit_backend_with_panes(1)?;
        let session_id = SessionId::new(2);
        let mut seq = 20_u64;

        harness
            .backend
            .spawn_session(unit_spawn_config(session_id)?)?;
        harness.backend.write_input(session_id, b"x")?;
        assert_eq!(harness.backend.session_tmux_pane_id(session_id), None);

        answer_new_window(&harness, &mut seq)?;
        let keys = answer_until(&harness, "send-keys ", &mut seq)?;
        assert!(keys.starts_with("send-keys -t %9 -H 78"), "got {keys:?}");
        assert_eq!(
            harness.backend.session_tmux_pane_id(session_id).as_deref(),
            Some("%9")
        );
        Ok(())
    }

    #[test]
    fn close_before_new_window_reply_kills_the_pane_once_it_binds() -> Result<(), CoreError> {
        let mut harness = setup_unit_backend_with_panes(1)?;
        let session_id = SessionId::new(2);
        let mut seq = 20_u64;

        harness
            .backend
            .spawn_session(unit_spawn_config(session_id)?)?;
        harness.backend.close_session(session_id)?;

        answer_new_window(&harness, &mut seq)?;
        let kill = answer_until(&harness, "kill-pane ", &mut seq)?;
        assert!(kill.contains("%9"), "got {kill:?}");
        assert_eq!(harness.backend.session_tmux_pane_id(session_id), None);
        Ok(())
    }

    #[test]
    fn force_kill_on_close_kills_adopted_remote_tmux_pane_without_leaving_unattached_orphan()
    -> Result<(), CoreError> {
        let mut harness = setup_unit_backend_with_panes(1)?;
        let adopted_session_id = SessionId::new(1);
        let mut seq = 20_u64;

        let pane_id = harness
            .backend
            .session_tmux_pane_id(adopted_session_id)
            .ok_or_else(|| CoreError::backend("unit test", "missing adopted pane id"))?;

        harness
            .backend
            .mark_force_kill_on_close(adopted_session_id);
        harness.backend.close_session(adopted_session_id)?;

        let kill = answer_until(&harness, "kill-pane ", &mut seq)?;
        assert!(kill.contains(&pane_id), "expected kill-pane for {pane_id}, got {kill:?}");
        assert_eq!(
            harness.backend.session_tmux_pane_id(adopted_session_id),
            None
        );
        assert!(
            harness.backend.unattached_live_panes().is_empty(),
            "force-killed adopted pane must not be returned to unattached_live_panes"
        );
        Ok(())
    }

    #[test]
    fn failed_new_window_reply_surfaces_as_session_error_and_forgets_the_session()
    -> Result<(), CoreError> {
        let mut harness = setup_unit_backend_with_panes(1)?;
        let session_id = SessionId::new(2);

        harness
            .backend
            .spawn_session(unit_spawn_config(session_id)?)?;
        let cmd = harness
            .client_in_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(cmd.starts_with("new-window "), "got {cmd:?}");
        send_unit_wire(
            &harness.server_out_tx,
            b"%begin 1 20 1\ncreate window failed\n%error 1 20 1\n",
        )?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut message = None;
        while message.is_none() && Instant::now() < deadline {
            message = harness
                .backend
                .poll_events()
                .into_iter()
                .find_map(|event| match event {
                    SessionOutputEvent::Error {
                        session_id: id,
                        message,
                    } if id == session_id => Some(message),
                    _ => None,
                });
            if message.is_none() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        let message = message.ok_or_else(|| CoreError::backend("unit test", "no Error event"))?;
        assert!(message.contains("create window failed"), "got {message:?}");
        assert!(matches!(
            harness.backend.write_input(session_id, b"x"),
            Err(CoreError::UnknownSession(id)) if id == session_id
        ));
        Ok(())
    }

    #[test]
    fn unanswered_new_window_fails_the_spawn_after_the_reply_deadline() -> Result<(), CoreError> {
        let mut harness = setup_unit_backend_with_panes(1)?;
        let session_id = SessionId::new(2);
        harness
            .backend
            .spawn_session(unit_spawn_config(session_id)?)?;

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut message = None;
        while message.is_none() && Instant::now() < deadline {
            message = harness
                .backend
                .poll_events()
                .into_iter()
                .find_map(|event| match event {
                    SessionOutputEvent::Error {
                        session_id: id,
                        message,
                    } if id == session_id => Some(message),
                    _ => None,
                });
            if message.is_none() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        let message = message.ok_or_else(|| CoreError::backend("unit test", "no Error event"))?;
        assert!(
            message.contains("did not answer new-window"),
            "got {message:?}"
        );
        Ok(())
    }

    #[test]
    fn command_slot_cas_enforces_exact_cap_and_never_underflows() {
        let counter = AtomicUsize::new(0);
        release_command_slot(&counter);
        assert_eq!(counter.load(Ordering::Acquire), 0);

        for _ in 0..MAX_QUEUED_WORKER_COMMANDS {
            assert_eq!(
                try_reserve_command_slot(&counter, MAX_QUEUED_WORKER_COMMANDS),
                Ok(())
            );
        }
        assert_eq!(
            try_reserve_command_slot(&counter, MAX_QUEUED_WORKER_COMMANDS),
            Err(())
        );
        assert_eq!(counter.load(Ordering::Acquire), MAX_QUEUED_WORKER_COMMANDS);

        release_command_slot(&counter);
        assert_eq!(
            counter.load(Ordering::Acquire),
            MAX_QUEUED_WORKER_COMMANDS - 1
        );
        assert_eq!(
            try_reserve_command_slot(&counter, MAX_QUEUED_WORKER_COMMANDS),
            Ok(())
        );
    }

    #[test]
    fn write_input_and_resize_session_promote_host_is_active_flag() -> Result<(), CoreError> {
        let UnitBackendHarness {
            mut backend,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes(1)?;
        let session_id = session_ids[0];

        let _ = backend.poll_events_prioritized(None);
        assert!(!backend.host_is_active.load(Ordering::Relaxed));

        backend.write_input(session_id, b"a")?;
        assert!(backend.host_is_active.load(Ordering::Relaxed));
        let _ = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;

        let _ = backend.poll_events_prioritized(None);
        assert!(!backend.host_is_active.load(Ordering::Relaxed));

        let next_size = TerminalSize::new(100, 30, 8, 16)?;
        backend.resize_session(session_id, next_size)?;
        assert!(backend.host_is_active.load(Ordering::Relaxed));
        let _ = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        Ok(())
    }

    #[test]
    fn write_input_then_first_output_records_one_echo_sample_and_close_forgets_it()
    -> Result<(), CoreError> {
        let UnitBackendHarness {
            mut backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes(1)?;
        let session_id = session_ids[0];
        assert_eq!(backend.echo_latency(session_id), None);

        let typed_at = Instant::now();
        backend.write_input(session_id, b"a")?;
        let send_keys = client_in_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(send_keys.starts_with("send-keys "));
        assert_eq!(backend.echo_latency(session_id), None, "no output yet");

        send_unit_wire(&server_out_tx, b"%output %0 a\n")?;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut echoed = false;
        while !echoed && Instant::now() < deadline {
            echoed = backend
                .poll_events_prioritized(Some(session_id))
                .iter()
                .any(|event| matches!(event, SessionOutputEvent::Output { .. }));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(echoed, "echo never arrived");
        let summary = backend
            .echo_latency(session_id)
            .ok_or_else(|| CoreError::backend("unit test", "missing echo sample"))?;
        assert_eq!(summary.sample_count, 1);
        assert!(summary.p50 <= typed_at.elapsed());

        backend.close_session(session_id)?;
        assert_eq!(backend.echo_latency(session_id), None);
        Ok(())
    }

    #[test]
    fn single_read_500_line_burst_coalesces_into_at_most_two_channel_chunks()
    -> Result<(), CoreError> {
        let UnitBackendHarness {
            backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes(1)?;
        let session_id = session_ids[0];

        let mut wire = String::with_capacity(500 * 32);
        let mut expected = String::with_capacity(500 * 18);
        for idx in 0..500_usize {
            wire.push_str(&format!("%output %0 chunk_line_{idx:03}\\015\\012\n"));
            expected.push_str(&format!("chunk_line_{idx:03}\r\n"));
        }
        send_unit_wire(&server_out_tx, wire.as_bytes())?;
        send_unit_wire(&server_out_tx, b"%window-renamed @0 ready\n")?;

        let list_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(list_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            b"%begin 2 6 1\n$0\twork\t@0\tready\t%0\t/workspace\t0\t\t\t100\tzsh\n%end 2 6 1\n",
        )?;
        assert!(
            client_in_rx
                .recv_timeout(Duration::from_millis(120))
                .is_err(),
            "coalesced 500-line burst must not schedule capture-pane resync"
        );

        let rx = backend
            .output_rxs
            .get(&session_id)
            .ok_or_else(|| CoreError::backend("unit test", "missing output channel"))?;
        let mut raw_chunks = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            raw_chunks.push(chunk);
        }
        assert!(
            !raw_chunks.is_empty() && raw_chunks.len() <= 2,
            "expected 500-line burst to coalesce into 1..=2 chunks, got {}",
            raw_chunks.len()
        );
        for chunk in &raw_chunks {
            assert!(chunk.len() <= MAX_COALESCED_WORKER_OUTPUT_BYTES);
        }
        let combined: Vec<u8> = raw_chunks.into_iter().flatten().collect();
        assert_eq!(String::from_utf8_lossy(&combined), expected);
        Ok(())
    }

    #[test]
    fn output_coalescer_splits_over_64kib_and_preserves_order_across_interleaved_panes()
    -> Result<(), CoreError> {
        let UnitBackendHarness {
            backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes(2)?;
        let session0 = session_ids[0];
        let session1 = session_ids[1];

        let mut wire = String::new();
        let mut expected0 = Vec::new();
        let mut expected1 = Vec::new();
        let payload_len = 4096usize;
        for block in 0..24_usize {
            let fill0 = b'A' + (block % 26) as u8;
            let fill1 = b'a' + (block % 26) as u8;
            let chunk0 = vec![fill0; payload_len];
            let chunk1 = vec![fill1; payload_len];
            wire.push_str("%output %0 ");
            wire.push_str(&String::from_utf8_lossy(&chunk0));
            wire.push('\n');
            wire.push_str("%output %1 ");
            wire.push_str(&String::from_utf8_lossy(&chunk1));
            wire.push('\n');
            expected0.extend_from_slice(&chunk0);
            expected1.extend_from_slice(&chunk1);
        }
        send_unit_wire(&server_out_tx, wire.as_bytes())?;
        send_unit_wire(&server_out_tx, b"%window-renamed @0 split-done\n")?;

        let list_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(list_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            concat!(
                "%begin 3 20 1\n",
                "$0\twork\t@0\tsplit-done\t%0\t/workspace\t0\t\t\t100\tzsh\n",
                "$0\twork\t@1\tzsh\t%1\t/workspace\t0\t\t\t101\tzsh\n",
                "%end 3 20 1\n",
            )
            .as_bytes(),
        )?;
        assert!(
            client_in_rx
                .recv_timeout(Duration::from_millis(120))
                .is_err(),
            "96 KiB interleaved burst must not schedule capture-pane resync"
        );

        for (sid, expected) in [(session0, expected0), (session1, expected1)] {
            let rx = backend
                .output_rxs
                .get(&sid)
                .ok_or_else(|| CoreError::backend("unit test", "missing output channel"))?;
            let mut chunks = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                assert!(
                    chunk.len() <= MAX_COALESCED_WORKER_OUTPUT_BYTES,
                    "chunk exceeded 64 KiB cap: {}",
                    chunk.len()
                );
                chunks.push(chunk);
            }
            assert!(
                chunks.len() >= 2 && chunks.len() <= 4,
                "expected 96 KiB burst to split into 2..=4 bounded chunks, got {}",
                chunks.len()
            );
            let reassembled: Vec<u8> = chunks.into_iter().flatten().collect();
            assert_eq!(reassembled, expected);
        }
        Ok(())
    }

    /// 10 MiB is more than the 128-chunk channel holds, so the worker must queue instead of dropping.
    #[test]
    fn ten_mib_active_flood_and_background_trickle_both_arrive_complete_without_resync()
    -> Result<(), CoreError> {
        let UnitBackendHarness {
            mut backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes(2)?;
        let (active, background) = (session_ids[0], session_ids[1]);

        let line_len = 4096usize;
        let mut expected_active = Vec::with_capacity(10 * 1024 * 1024);
        let mut expected_background = Vec::new();
        for idx in 0..(10 * 1024 * 1024 / line_len) {
            let mut line = format!("A{idx:07}").into_bytes();
            line.resize(line_len, b'a' + (idx % 26) as u8);
            let mut wire = b"%output %0 ".to_vec();
            wire.extend_from_slice(&line);
            wire.push(b'\n');
            expected_active.extend_from_slice(&line);
            if idx % 20 == 0 {
                let note = format!("B{idx:07}");
                wire.extend_from_slice(format!("%output %1 {note}\n").as_bytes());
                expected_background.extend_from_slice(note.as_bytes());
            }
            send_unit_wire(&server_out_tx, &wire)?;
        }
        assert!(expected_background.len() >= 1024);
        send_unit_wire(&server_out_tx, b"%window-renamed @0 flood-done\n")?;

        let list_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(list_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            concat!(
                "%begin 3 20 1\n",
                "$0\twork\t@0\tflood-done\t%0\t/workspace\t0\t\t\t100\tzsh\n",
                "$0\twork\t@1\tzsh\t%1\t/workspace\t0\t\t\t101\tzsh\n",
                "%end 3 20 1\n",
            )
            .as_bytes(),
        )?;

        let mut got_active = Vec::new();
        let mut got_background = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline
            && (got_active.len() < expected_active.len()
                || got_background.len() < expected_background.len())
        {
            for event in backend.poll_events_prioritized(Some(active)) {
                if let owo_mux_core::SessionOutputEvent::Output { session_id, bytes } = event {
                    if session_id == active {
                        got_active.extend_from_slice(&bytes);
                    } else if session_id == background {
                        got_background.extend_from_slice(&bytes);
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
        }

        assert!(
            client_in_rx
                .try_iter()
                .all(|cmd| !cmd.starts_with("capture-pane")),
            "a flood must not schedule a capture-pane resync"
        );
        assert_eq!(got_background, expected_background);
        assert!(
            got_active == expected_active,
            "active flood must arrive complete and in order (got {} of {} bytes)",
            got_active.len(),
            expected_active.len()
        );
        Ok(())
    }

    #[test]
    fn flood_past_backlog_cap_falls_back_to_one_capture_pane_resync() -> Result<(), CoreError> {
        let UnitBackendHarness {
            backend: _backend,
            server_out_tx,
            client_in_rx,
            ..
        } = setup_unit_backend_with_panes(1)?;

        let line = vec![b'x'; 64 * 1024];
        let flood_bytes = super::MAX_BACKLOGGED_REMOTE_BYTES_PER_SESSION
            + 129 * MAX_COALESCED_WORKER_OUTPUT_BYTES;
        for _ in 0..flood_bytes.div_ceil(line.len()) {
            let mut wire = b"%output %0 ".to_vec();
            wire.extend_from_slice(&line);
            wire.push(b'\n');
            send_unit_wire(&server_out_tx, &wire)?;
        }
        send_unit_wire(&server_out_tx, b"%window-renamed @0 flood-done\n")?;

        let list_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(list_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            b"%begin 3 20 1\n$0\twork\t@0\tflood-done\t%0\t/workspace\t0\t\t\t100\tzsh\n%end 3 20 1\n",
        )?;
        let modes_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(
            modes_cmd.starts_with("display-message -p -t %0 "),
            "overflowing the backlog cap must pipeline a pane-modes query first, got {modes_cmd:?}"
        );
        let resync_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
        assert!(
            resync_cmd.starts_with("capture-pane "),
            "overflowing the backlog cap must schedule a resync, got {resync_cmd:?}"
        );
        Ok(())
    }

    #[test]
    fn multi_chunk_send_keys_coalesces_into_single_write_and_flush() -> Result<(), CoreError> {
        let UnitBackendHarness {
            mut backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            write_calls,
            flush_calls,
            ..
        } = setup_unit_backend_with_panes(1)?;
        let session_id = session_ids[0];

        write_calls.store(0, Ordering::SeqCst);
        flush_calls.store(0, Ordering::SeqCst);

        let paste = vec![b'a'; 700];
        backend.write_input(session_id, &paste)?;

        for seq in 10..13_u64 {
            let cmd = client_in_rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|err| CoreError::backend("unit test", err.to_string()))?;
            assert!(
                cmd.starts_with("send-keys -t %0 -H "),
                "expected send-keys -H command, got {cmd:?}"
            );
            send_unit_wire(
                &server_out_tx,
                format!("%begin 4 {seq} 1\n%end 4 {seq} 1\n").as_bytes(),
            )?;
        }
        assert_eq!(
            write_calls.load(Ordering::SeqCst),
            1,
            "expected 3 send-keys -H chunks to coalesce into 1 write_all call"
        );
        assert_eq!(
            flush_calls.load(Ordering::SeqCst),
            1,
            "expected 3 send-keys -H chunks to coalesce into 1 flush call"
        );
        Ok(())
    }

    #[test]
    fn worker_command_cas_cap_rejects_257th_command_and_recovers_after_drain()
    -> Result<(), CoreError> {
        let UnitBackendHarness {
            mut backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            gate,
            ..
        } = setup_unit_backend_with_panes(1)?;
        let session_id = session_ids[0];

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        {
            let mut guard = gate
                .lock()
                .map_err(|_| CoreError::backend("unit test", "gate mutex poisoned"))?;
            *guard = Some((entered_tx, release_rx));
        }

        backend.write_input(session_id, b"hold")?;
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("wait for blocked write", err.to_string()))?;

        for _ in 0..MAX_QUEUED_WORKER_COMMANDS {
            backend.write_input(session_id, b"x")?;
        }
        let overflow = backend.write_input(session_id, b"overflow");
        assert_eq!(
            overflow,
            Err(CoreError::backend(
                "write remote tmux input",
                format!(
                    "remote host devbox command queue is full (cap {MAX_QUEUED_WORKER_COMMANDS})"
                ),
            ))
        );

        release_tx
            .send(())
            .map_err(|err| CoreError::backend("release write gate", err.to_string()))?;
        for seq in 20..(20 + MAX_QUEUED_WORKER_COMMANDS as u64 + 1) {
            let cmd = client_in_rx
                .recv_timeout(Duration::from_secs(3))
                .map_err(|err| CoreError::backend("drain queued send-keys", err.to_string()))?;
            assert!(cmd.starts_with("send-keys -t %0 -H "));
            send_unit_wire(
                &server_out_tx,
                format!("%begin 5 {seq} 1\n%end 5 {seq} 1\n").as_bytes(),
            )?;
        }

        backend.write_input(session_id, b"recovered")?;
        let recovered_cmd = client_in_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("recv recovered send-keys", err.to_string()))?;
        assert_eq!(
            recovered_cmd,
            "send-keys -t %0 -H 72 65 63 6f 76 65 72 65 64\n"
        );
        Ok(())
    }

    #[test]
    fn adaptive_liveness_poll_backoff_doubles_when_idle_and_resets_immediately_on_activity() {
        let base = Duration::from_secs(1);
        let mut backoff = AdaptiveLivenessPollBackoff::new(base);
        assert_eq!(backoff.base_interval(), Duration::from_secs(1));
        assert_eq!(backoff.max_interval(), Duration::from_secs(8));
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(2));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(4));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(8));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(8));

        backoff.on_poll_completed(true);
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));

        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(2));
        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(4));

        backoff.record_activity();
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));
        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));
        backoff.on_poll_completed(false);
        assert_eq!(backoff.current_interval(), Duration::from_secs(2));

        backoff.reset();
        assert_eq!(backoff.current_interval(), Duration::from_secs(1));
    }

    #[test]
    fn remote_tmux_worker_backs_off_idle_list_panes_and_resets_on_output_input_and_topology()
    -> Result<(), CoreError> {
        let base = Duration::from_millis(100);
        let UnitBackendHarness {
            mut backend,
            server_out_tx,
            client_in_rx,
            session_ids,
            ..
        } = setup_unit_backend_with_panes_and_poll(1, base)?;
        let session_id = session_ids[0];
        assert!(backend.tracks_metadata_dirty());
        let initial_snapshot = backend.session_metadata_snapshot(session_id);
        assert_eq!(
            initial_snapshot.working_directory.as_deref(),
            Some("/workspace")
        );
        assert_eq!(initial_snapshot.foreground_command.as_deref(), Some("zsh"));

        let idle_reply = "$0\twork\t@0\tzsh\t%0\t/workspace\t0\t\t\t100\tzsh\tdevbox\n";
        let mut seq = 30_u64;
        let mut poll_gaps = Vec::new();
        let mut last_poll_at = Instant::now();
        for _ in 0..4 {
            let cmd = client_in_rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|err| CoreError::backend("wait idle list-panes", err.to_string()))?;
            assert!(cmd.starts_with("list-panes "));
            let now = Instant::now();
            poll_gaps.push(now.saturating_duration_since(last_poll_at));
            last_poll_at = now;
            send_unit_wire(
                &server_out_tx,
                format!("%begin 6 {seq} 1\n{idle_reply}%end 6 {seq} 1\n").as_bytes(),
            )?;
            seq += 1;
        }
        assert!(
            poll_gaps[3] > Duration::from_millis(300),
            "expected 4th idle list-panes interval to back off well above 100ms base, got {:?}",
            poll_gaps
        );

        let _ = backend.take_metadata_dirty();
        thread::sleep(Duration::from_millis(110));
        send_unit_wire(&server_out_tx, b"%output %0 hi\\012\n")?;
        // Without the reset the next poll lands 800 ms after the last one, so 500 ms proves it while leaving room for load.
        let reset_cmd = client_in_rx
            .recv_timeout(Duration::from_millis(500))
            .map_err(|err| CoreError::backend("wait post-output list-panes", err.to_string()))?;
        assert!(reset_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            format!(
                "%begin 6 {seq} 1\n$0\twork\t@0\tclaude\t%0\t/workspace/repo\t0\t\t\t100\tclaude\t✳ Claude Code\n%end 6 {seq} 1\n"
            )
            .as_bytes(),
        )?;
        seq += 1;

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !backend.take_metadata_dirty() {
            thread::sleep(Duration::from_millis(5));
        }
        let updated = backend.session_metadata_snapshot(session_id);
        assert_eq!(
            updated.working_directory.as_deref(),
            Some("/workspace/repo")
        );
        assert_eq!(updated.foreground_command.as_deref(), Some("claude"));
        assert_eq!(updated.pane_title.as_deref(), Some("✳ Claude Code"));
        assert_eq!(
            updated.liveness,
            Some(owo_mux_core::SessionProcessLiveness {
                foreground_job_active: true,
            })
        );

        backend.write_input(session_id, b"ls\n")?;
        let mut saw_send_keys = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !saw_send_keys {
            let cmd = client_in_rx
                .recv_timeout(Duration::from_secs(1))
                .map_err(|err| CoreError::backend("wait write_input", err.to_string()))?;
            if cmd.starts_with("send-keys ") {
                saw_send_keys = true;
            }
            send_unit_wire(
                &server_out_tx,
                format!("%begin 6 {seq} 1\n{idle_reply}%end 6 {seq} 1\n").as_bytes(),
            )?;
            seq += 1;
        }
        assert!(saw_send_keys);

        send_unit_wire(&server_out_tx, b"%window-add @1\n")?;
        let topo_cmd = client_in_rx
            .recv_timeout(Duration::from_millis(200))
            .map_err(|err| CoreError::backend("wait topology list-panes", err.to_string()))?;
        assert!(topo_cmd.starts_with("list-panes "));
        send_unit_wire(
            &server_out_tx,
            format!("%begin 6 {seq} 1\n{idle_reply}%end 6 {seq} 1\n").as_bytes(),
        )?;
        Ok(())
    }

    #[test]
    fn active_pane_pids_provider_collects_attached_unattached_and_server_pids_ignoring_zero()
    -> Result<(), CoreError> {
        let UnitBackendHarness { mut backend, .. } =
            setup_unit_backend_with_panes_and_poll(0, Duration::from_secs(60))?;
        let server_pid = Arc::new(AtomicU32::new(7777));
        backend.local_server_pid = Some(Arc::clone(&server_pid));

        let make_pane = |pane_id: &str, pane_pid: Option<u32>| DiscoveredRemotePane {
            host_id: HostId::new("local"),
            pane: TmuxPaneInfo {
                session_id: "$1".into(),
                session_name: "owo-mux-local".into(),
                window_id: "@1".into(),
                window_name: "zsh".into(),
                pane_id: pane_id.into(),
                working_directory: None,
                is_dead: false,
                dead_status: None,
                dead_signal: None,
                pane_pid,
                current_command: Some("zsh".into()),
                pane_title: None,
            },
        };

        if let Ok(mut infos) = backend.session_pane_infos.lock() {
            infos.insert(SessionId::new(1), (make_pane("%1", Some(1001)), false));
            infos.insert(SessionId::new(2), (make_pane("%2", Some(0)), false));
            infos.insert(SessionId::new(3), (make_pane("%3", None), false));
        }
        if let Ok(mut unattached) = backend.unattached_live_panes.lock() {
            unattached.push(make_pane("%4", Some(2002)));
            unattached.push(make_pane("%5", Some(0)));
        }

        let provider = backend.active_pane_pids_provider();
        let pids = provider().ok_or_else(|| CoreError::backend("test", "expected Some pids"))?;
        assert!(pids.contains(&7777));
        assert!(pids.contains(&1001));
        assert!(pids.contains(&2002));
        assert!(!pids.contains(&0));
        assert_eq!(pids.len(), 3);
        Ok(())
    }

    struct UnitQueuedTransport(VecDeque<Result<TmuxTransportConnection, CoreError>>);

    impl TmuxTransport for UnitQueuedTransport {
        fn connect(&mut self) -> Result<TmuxTransportConnection, CoreError> {
            self.0
                .pop_front()
                .unwrap_or_else(|| Err(CoreError::backend("unit transport", "exhausted")))
        }
    }

    fn make_unit_connection() -> (TmuxTransportConnection, Sender<Vec<u8>>, Receiver<String>) {
        let (server_out_tx, server_out_rx) = mpsc::channel();
        let (client_in_tx, client_in_rx) = mpsc::channel();
        let shutdown_tx = server_out_tx.clone();
        let conn = TmuxTransportConnection {
            stdin: Box::new(UnitChannelWriter {
                tx: client_in_tx,
                pending: Vec::new(),
                write_calls: Arc::new(AtomicUsize::new(0)),
                flush_calls: Arc::new(AtomicUsize::new(0)),
                gate: Arc::new(Mutex::new(None)),
            }),
            stdout: Box::new(UnitChannelReader {
                rx: server_out_rx,
                buf: VecDeque::new(),
            }),
            shutdown: Box::new(move || {
                let _ = shutdown_tx.send(Vec::new());
            }),
        };
        (conn, server_out_tx, client_in_rx)
    }

    fn recv_unit_cmd(rx: &Receiver<String>) -> Result<String, CoreError> {
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("unit test recv cmd", err.to_string()))
    }

    #[test]
    fn spawn_from_idle_empty_defers_new_window_until_handshake_confirms() -> Result<(), CoreError> {
        let (conn, server_out_tx, client_in_rx) = make_unit_connection();
        let config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let mut backend = RemoteTmuxSessionBackend::with_transport_options_wakeup_and_idle(
            config,
            UnitQueuedTransport(VecDeque::from([Ok(conn)])),
            Duration::from_secs(30),
            Duration::from_secs(30),
            RemoteTmuxOptions::default(),
            None,
            true,
        )?;
        assert_eq!(
            backend.connection_status(),
            RemoteConnectionStatus::Disconnected
        );

        let session_id = SessionId::new(101);
        backend.spawn_session(unit_spawn_config(session_id)?)?;
        backend.write_input(session_id, b"hi\n")?;

        assert!(recv_unit_cmd(&client_in_rx)?.starts_with("refresh-client -f pause-after="));
        assert!(recv_unit_cmd(&client_in_rx)?.starts_with("list-panes -s -F "));
        assert!(
            client_in_rx
                .recv_timeout(Duration::from_millis(60))
                .is_err(),
            "new-window must stay deferred until handshake confirmation"
        );

        // Confirm handshake and reply to startup commands (including bootstrap pane %0).
        send_unit_wire(&server_out_tx, b"%begin 10 1 0\n%end 10 1 0\n")?;
        send_unit_wire(&server_out_tx, b"%begin 10 2 1\n%end 10 2 1\n")?;
        send_unit_wire(
            &server_out_tx,
            b"%begin 10 3 1\n$0\twork\t@0\tbootstrap\t%0\t/workspace\t0\t\t\t100\tzsh\n%end 10 3 1\n",
        )?;

        let mut seq = 4_u64;
        loop {
            let cmd = recv_unit_cmd(&client_in_rx)?;
            if cmd.starts_with("new-window ") {
                send_unit_wire(
                    &server_out_tx,
                    format!(
                        "%begin 10 {seq} 1\n$0\twork\t@1\tspawned\t%1\t/workspace\t0\t\t\t200\tzsh\n%end 10 {seq} 1\n"
                    )
                    .as_bytes(),
                )?;
                seq += 1;
                break;
            }
            send_unit_wire(
                &server_out_tx,
                format!("%begin 10 {seq} 1\n%end 10 {seq} 1\n").as_bytes(),
            )?;
            seq += 1;
        }

        let mut replayed = false;
        for _ in 0..8 {
            let cmd = recv_unit_cmd(&client_in_rx)?;
            send_unit_wire(
                &server_out_tx,
                format!("%begin 10 {seq} 1\n%end 10 {seq} 1\n").as_bytes(),
            )?;
            seq += 1;
            if cmd.starts_with("send-keys -t %1 -H ") {
                replayed = true;
                break;
            }
        }
        assert!(replayed, "expected deferred input replay onto %1");
        assert_eq!(
            backend.session_tmux_pane_id(session_id).as_deref(),
            Some("%1")
        );
        Ok(())
    }

    #[test]
    fn spawn_while_reconnecting_wakes_out_of_backoff_and_defers_until_handshake()
    -> Result<(), CoreError> {
        let (conn, server_out_tx, client_in_rx) = make_unit_connection();
        let config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let mut backend = RemoteTmuxSessionBackend::with_transport(
            config,
            UnitQueuedTransport(VecDeque::from([
                Err(CoreError::backend("ssh connect", "connection refused")),
                Ok(conn),
            ])),
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && !matches!(
                backend.connection_status(),
                RemoteConnectionStatus::Reconnecting { .. }
            )
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            backend.connection_status(),
            RemoteConnectionStatus::Reconnecting { .. }
        ));

        let session_id = SessionId::new(102);
        backend.spawn_session(unit_spawn_config(session_id)?)?;
        backend.write_input(session_id, b"wake\n")?;

        // Must wake immediately out of the 30 s backoff, not wait for the timer.
        assert!(recv_unit_cmd(&client_in_rx)?.starts_with("refresh-client -f pause-after="));
        assert!(recv_unit_cmd(&client_in_rx)?.starts_with("list-panes -s -F "));
        assert!(
            client_in_rx
                .recv_timeout(Duration::from_millis(60))
                .is_err(),
            "new-window must stay deferred until handshake confirmation"
        );

        send_unit_wire(&server_out_tx, b"%begin 20 1 0\n%end 20 1 0\n")?;
        send_unit_wire(&server_out_tx, b"%begin 20 2 1\n%end 20 2 1\n")?;
        send_unit_wire(&server_out_tx, b"%begin 20 3 1\n%end 20 3 1\n")?;

        let new_win = recv_unit_cmd(&client_in_rx)?;
        assert!(
            new_win.starts_with("new-window "),
            "expected deferred new-window after handshake, got {new_win:?}"
        );
        send_unit_wire(
            &server_out_tx,
            b"%begin 20 4 1\n$0\twork\t@1\tspawned\t%1\t/workspace\t0\t\t\t201\tzsh\n%end 20 4 1\n",
        )?;

        let mut replayed = false;
        for seq in 5_u64..11 {
            let cmd = recv_unit_cmd(&client_in_rx)?;
            send_unit_wire(
                &server_out_tx,
                format!("%begin 20 {seq} 1\n%end 20 {seq} 1\n").as_bytes(),
            )?;
            if cmd.starts_with("send-keys -t %1 -H ") {
                replayed = true;
                break;
            }
        }
        assert!(replayed, "expected deferred input replay onto %1");
        assert_eq!(
            backend.session_tmux_pane_id(session_id).as_deref(),
            Some("%1")
        );
        Ok(())
    }

    #[test]
    fn spawn_while_disconnected_not_idle_reconnects_and_defers_until_handshake()
    -> Result<(), CoreError> {
        let (conn1, server_out_tx1, client_in_rx1) = make_unit_connection();
        let (conn2, server_out_tx2, client_in_rx2) = make_unit_connection();
        let config = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let mut backend = RemoteTmuxSessionBackend::with_transport(
            config,
            UnitQueuedTransport(VecDeque::from([Ok(conn1), Ok(conn2)])),
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;

        // Complete initial handshake on conn1 so idle_empty is false and status is Connected.
        assert!(recv_unit_cmd(&client_in_rx1)?.starts_with("refresh-client -f pause-after="));
        assert!(recv_unit_cmd(&client_in_rx1)?.starts_with("list-panes -s -F "));
        send_unit_wire(&server_out_tx1, b"%begin 30 1 0\n%end 30 1 0\n")?;
        send_unit_wire(&server_out_tx1, b"%begin 30 2 1\n%end 30 2 1\n")?;
        send_unit_wire(&server_out_tx1, b"%begin 30 3 1\n%end 30 3 1\n")?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && backend.connection_status() != RemoteConnectionStatus::Connected
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            backend.connection_status(),
            RemoteConnectionStatus::Connected
        );

        // Drop conn1 so worker enters disconnected-not-idle (connection = None, idle_empty = false).
        send_unit_wire(&server_out_tx1, b"")?;
        drop(server_out_tx1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && !matches!(
                backend.connection_status(),
                RemoteConnectionStatus::Reconnecting { .. }
            )
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            backend.connection_status(),
            RemoteConnectionStatus::Reconnecting { .. }
        ));

        let session_id = SessionId::new(103);
        backend.spawn_session(unit_spawn_config(session_id)?)?;

        // Must reconnect onto conn2 immediately and defer new-window until handshake confirms.
        assert!(recv_unit_cmd(&client_in_rx2)?.starts_with("refresh-client -f pause-after="));
        assert!(recv_unit_cmd(&client_in_rx2)?.starts_with("list-panes -s -F "));
        assert!(
            client_in_rx2
                .recv_timeout(Duration::from_millis(60))
                .is_err(),
            "new-window must stay deferred until handshake confirmation"
        );

        send_unit_wire(&server_out_tx2, b"%begin 31 1 0\n%end 31 1 0\n")?;
        send_unit_wire(&server_out_tx2, b"%begin 31 2 1\n%end 31 2 1\n")?;
        send_unit_wire(&server_out_tx2, b"%begin 31 3 1\n%end 31 3 1\n")?;

        let new_win = recv_unit_cmd(&client_in_rx2)?;
        assert!(
            new_win.starts_with("new-window "),
            "expected deferred new-window after handshake, got {new_win:?}"
        );
        send_unit_wire(
            &server_out_tx2,
            b"%begin 31 4 1\n$0\twork\t@2\tspawned\t%2\t/workspace\t0\t\t\t202\tzsh\n%end 31 4 1\n",
        )?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && backend.session_tmux_pane_id(session_id).as_deref() != Some("%2")
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            backend.session_tmux_pane_id(session_id).as_deref(),
            Some("%2")
        );
        Ok(())
    }

    #[test]
    fn spawn_reply_deadline_is_15s_and_only_expires_active_deadlines() {
        assert_eq!(super::SPAWN_REPLY_DEADLINE, Duration::from_secs(15));
        let deferred = super::PendingSpawn {
            deadline: None,
            deferred: Vec::new(),
        };
        let active = super::PendingSpawn {
            deadline: Some(Instant::now() + super::SPAWN_REPLY_DEADLINE),
            deferred: Vec::new(),
        };
        let now = Instant::now();
        assert!(deferred.deadline.is_none());
        assert!(!deferred.deadline.is_some_and(|d| now >= d));
        assert!(!active.deadline.is_some_and(|d| now >= d));
    }
}
