use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_mux_core::{
    ActivePtyPidSnapshot, AgentRegistry, CoreError, DEFAULT_FALLBACK_LOGIN_SHELL,
    INTERACTIVE_SHELL_COMMANDS, OWO_MUX_SESSION_ID_ENV, SessionBackend, SessionId,
    SessionMetadataSnapshot, SessionOutputEvent, SessionProcessLiveness, SessionSpawnConfig,
    TerminalSize, compute_redraw_bounce_size, is_idle_shell_command,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::agent_shim::zsh_shim_env;
use crate::control_socket::{PtyPidProvider, PtySessionPidProvider};
use crate::macos_qos::{ThreadQosClass, apply_thread_qos, sync_thread_qos_for_active};
use crate::wakeup::WakeupSignal;

/// Read buffer size (64 KiB) reducing read syscalls and lifting multi-session PTY throughput.
const PTY_READ_BUFFER_BYTES: usize = 65_536;
/// Bounded per-Session PTY output queue depth preventing noisy background Sessions from blocking the active Session.
const MAX_QUEUED_CHUNKS_PER_SESSION: usize = 128;
/// Maximum active-Session chunks coalesced per poll tick so bursts never starve input.
const MAX_ACTIVE_CHUNKS_PER_POLL: usize = 64;
/// Maximum combined background-Session chunks drained per poll tick across round-robin sessions.
const MAX_BACKGROUND_CHUNKS_PER_POLL: usize = 64;
/// Output bytes drained per backend poll tick across all its Sessions (about 512 KiB) so main-thread VT parsing stays under about 4 ms per frame.
const MAX_OUTPUT_BYTES_PER_POLL: usize = 512 * 1024;
/// Bounded per-session write queue so large pastes never block the GPUI main thread.
const MAX_QUEUED_PTY_WRITES: usize = 256;
/// Background probe cadence while a foreground job or fresh command warmup is active.
const PROBE_ACTIVE_INTERVAL: Duration = Duration::from_millis(120);
/// Background probe cadence when all local PTY shells are idle at their prompt.
const PROBE_IDLE_INTERVAL: Duration = Duration::from_millis(1_000);
/// Minimum stagger slice between consecutive Sessions during a background probe sweep.
const PROBE_MIN_STAGGER_SLICE: Duration = Duration::from_millis(20);
/// Warmup window after spawn or Enter during which liveness probes stay on the fast cadence.
const PROBE_WARMUP_DURATION: Duration = Duration::from_secs(2);
/// Window after an authoritative OSC 7 cwd update during which `proc_pidinfo` cwd probes are skipped.
const OSC7_CWD_FRESHNESS_WINDOW: Duration = Duration::from_secs(10);
/// Delay between the redraw bounce `TIOCSWINSZ` and restoring the exact size so `SIGWINCH` does not coalesce in TUIs.
const REDRAW_BOUNCE_RESTORE_DELAY: Duration = Duration::from_millis(40);
/// POSIX `EIO` (errno 5 on macOS/BSD), returned when reading a PTY master after slave exit.
const POSIX_EIO_ERRNO: i32 = 5;
/// POSIX `ESRCH` (errno 3 on macOS/BSD), returned when signaling an already-exited child process.
const POSIX_ESRCH_ERRNO: i32 = 3;
/// Fallback UTF-8 locale applied when both `LANG` and `LC_ALL` are absent (`PROG-051`, `RULE-027`).
pub(crate) const DEFAULT_UTF8_LANG: &str = "en_US.UTF-8";
/// Truecolor hint advertised to local shells and isolated `tmux` servers (`PROG-051`, `RULE-027`).
pub(crate) const DEFAULT_COLORTERM: &str = "truecolor";
/// Terminal program identifier advertised to local shells and isolated `tmux` servers (`PROG-051`, `RULE-027`).
pub const DEFAULT_TERM_PROGRAM: &str = "OwOMux";

/// Returns the default parent environment variables scrubbed from local PTY and `tmux` children:
/// universal base terminal vars plus the union of built-in `AgentProfile::scrub_env` entries (`RULE-027`).
pub(crate) fn default_scrubbed_env_vars() -> Vec<String> {
    AgentRegistry::builtin_ref().all_scrub_env_vars()
}

/// Shared master PTY handle allowing safe resizing on the main thread and off-thread `tcgetpgrp` probing.
type SharedMasterPty = Arc<Mutex<Box<dyn MasterPty + Send>>>;

/// Foreground process names whose local `proc_pidinfo` cwd stays pinned to the launch directory while remote OSC 7 tracks the real path.
const REMOTE_TRANSPORT_COMMANDS: [&str; 4] = ["ssh", "slogin", "mosh-client", "telnet"];

/// Probe metadata for one live local PTY Session inspected by the background utility probe thread.
struct ProbeTarget {
    /// Session identifier whose OS process state is being probed.
    session_id: SessionId,
    /// Shared master PTY handle used for `tcgetpgrp` foreground-group queries.
    master: SharedMasterPty,
    /// Login shell or child PID returned when spawning the PTY process.
    shell_pid: Option<u32>,
    /// Whether POSIX interactive shell job-control heuristics apply to `shell_pid`.
    is_interactive_shell: bool,
    /// Deadline until which authoritative OSC 7 cwd updates suppress `proc_pidinfo` probes.
    osc7_fresh_until: Option<Instant>,
    /// Whether `cached_cwds` currently holds an authoritative OSC 7 update that must not be overwritten while a remote transport is foreground.
    osc7_cwd_authoritative: bool,
    /// Deadline until which recently spawned or submitted Sessions stay on the fast probe cadence.
    warmup_until: Option<Instant>,
}

/// Scheduled post-bounce `TIOCSWINSZ` restore keeping `SIGWINCH` distinct so TUIs observe the bounce size before restoring.
struct PendingRedrawRestore {
    /// Shared master PTY handle resized back to `target_size` once `restore_at` elapses.
    master: SharedMasterPty,
    /// Exact viewport dimensions restored after the bounce window.
    target_size: TerminalSize,
    /// Monotonic deadline when the restore resize executes.
    restore_at: Instant,
}

/// Shared registry and cached OS probe results updated exclusively by the background `QOS_CLASS_UTILITY` probe thread.
#[derive(Default)]
struct PtyProbeState {
    /// Live local PTY targets checked by the background probe loop.
    targets: Vec<ProbeTarget>,
    /// Latest probed Layer 2 process liveness keyed by `SessionId`.
    cached_liveness: HashMap<SessionId, SessionProcessLiveness>,
    /// Latest probed or OSC 7-refreshed working directory keyed by `SessionId`.
    cached_cwds: HashMap<SessionId, String>,
    /// Latest probed foreground process name (`proc_name(tcgetpgrp)`) keyed by `SessionId`.
    cached_foreground_commands: HashMap<SessionId, String>,
    /// Flag instructing the background probe thread to exit cleanly on backend `Drop`.
    shutdown: bool,
    /// Session requesting an immediate priority probe after spawn or Enter submission.
    priority_session: Option<SessionId>,
    /// Pending delayed `TIOCSWINSZ` restores scheduled by `force_redraw_session` (cancelled on explicit resize or close).
    pending_redraw_restores: HashMap<SessionId, PendingRedrawRestore>,
}

/// Live handles and metadata for one local PTY Session owned by `LocalPtySessionBackend`.
struct LiveLocalPtySession {
    /// Master PTY handle shared with the background probe thread for window resizes and `tcgetpgrp`.
    master: SharedMasterPty,
    /// Per-Session bounded output/exit receiver eliminating cross-session head-of-line blocking.
    output_rx: Receiver<SessionOutputEvent>,
    /// Bounded channel forwarding user bytes to the dedicated per-Session writer thread.
    write_tx: SyncSender<Vec<u8>>,
    /// Thread-safe child process killer used on `close_session` and backend `Drop`.
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// Atomic hint letting the Session's reader thread promote to `UserInteractive` when active or `Utility` when background.
    is_active: Arc<AtomicBool>,
}

/// Native macOS local PTY `SessionBackend` built on `portable-pty`.
///
/// Spawns the user's real login shell or command with zero prompt injection and zero
/// modifications to agent CLI configs so native CLI OAuth matches iTerm2 identically.
pub struct LocalPtySessionBackend {
    /// Active local PTY Sessions keyed deterministically by `SessionId`.
    sessions: BTreeMap<SessionId, LiveLocalPtySession>,
    /// Unbounded lifecycle channel carrying writer-thread errors without blocking on output backpressure.
    lifecycle_tx: Sender<SessionOutputEvent>,
    /// Receiving end for writer-thread error events.
    lifecycle_rx: Receiver<SessionOutputEvent>,
    /// Optional coalescing wakeup signal triggered by reader/writer/probe threads.
    wakeup_signal: Option<WakeupSignal>,
    /// Rotating cursor ensuring fair round-robin draining across background Sessions.
    bg_poll_cursor: usize,
    /// Shared probe registry and cached liveness/cwd state guarded by a `Condvar`.
    probe_state: Arc<(Mutex<PtyProbeState>, Condvar)>,
    /// Flag raised by the background probe thread whenever cached liveness or cwd changes.
    metadata_dirty: Arc<AtomicBool>,
    /// Lazily spawned `QOS_CLASS_UTILITY` background thread running staggered `tcgetpgrp`/`proc_pidinfo` probes.
    probe_thread: Option<JoinHandle<()>>,
    /// Universal base + configured `[agents.*].scrub_env` parent environment variables unset before spawning child processes.
    scrubbed_env_vars: Vec<String>,
}

impl Default for LocalPtySessionBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalPtySessionBackend {
    /// Creates a new local PTY Session manager with per-Session 64 KiB bounded channels.
    pub fn new() -> Self {
        Self::create(None, default_scrubbed_env_vars())
    }

    /// Creates a new local PTY Session manager wired to an event-driven `WakeupSignal`.
    pub fn with_wakeup_signal(wakeup_signal: WakeupSignal) -> Self {
        Self::create(Some(wakeup_signal), default_scrubbed_env_vars())
    }

    /// Creates a new local PTY Session manager with an optional `WakeupSignal` and explicit parent env scrub list.
    pub fn with_wakeup_and_scrub_env(
        wakeup_signal: Option<WakeupSignal>,
        scrubbed_env_vars: Vec<String>,
    ) -> Self {
        Self::create(wakeup_signal, scrubbed_env_vars)
    }

    /// Returns the effective list of parent environment variables stripped before spawning local PTY processes.
    pub fn scrubbed_env_vars(&self) -> &[String] {
        &self.scrubbed_env_vars
    }

    /// Constructs a `LocalPtySessionBackend` with an optional coalescing wakeup signal and env scrub list.
    fn create(wakeup_signal: Option<WakeupSignal>, scrubbed_env_vars: Vec<String>) -> Self {
        let (lifecycle_tx, lifecycle_rx) = mpsc::channel();
        Self {
            sessions: BTreeMap::new(),
            lifecycle_tx,
            lifecycle_rx,
            wakeup_signal,
            bg_poll_cursor: 0,
            probe_state: Arc::new((Mutex::new(PtyProbeState::default()), Condvar::new())),
            metadata_dirty: Arc::new(AtomicBool::new(false)),
            probe_thread: None,
            scrubbed_env_vars,
        }
    }

    /// Resolves the default user login shell from `$SHELL`, falling back to `DEFAULT_FALLBACK_LOGIN_SHELL`.
    pub fn default_login_shell() -> String {
        std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FALLBACK_LOGIN_SHELL.to_string())
    }

    /// Triggers the optional wakeup signal so the UI drains remaining queued Session events.
    fn signal_wakeup(&self) {
        if let Some(signal) = &self.wakeup_signal {
            signal.signal();
        }
    }

    /// Returns a lock-light snapshot callback yielding all live local PTY child PIDs for `control.sock` ancestry enforcement.
    ///
    /// Returns `None` if `probe_state` is poisoned so the control socket fails closed (`ControlPeerOrigin::Unverified`).
    pub fn active_pty_pids_provider(&self) -> PtyPidProvider {
        let probe_state = Arc::clone(&self.probe_state);
        Arc::new(move || {
            let (lock, _) = &*probe_state;
            let guard = lock.lock().ok()?;
            Some(
                guard
                    .targets
                    .iter()
                    .filter_map(|target| target.shell_pid)
                    .filter(|&pid| pid > 0)
                    .collect(),
            )
        })
    }

    /// Returns a lock-light snapshot callback yielding active local PTY root PIDs and their owning
    /// `SessionId` mappings for `control.sock` fail-closed peer-session ownership enforcement.
    pub fn active_pty_sessions_provider(&self) -> PtySessionPidProvider {
        let probe_state = Arc::clone(&self.probe_state);
        Arc::new(move || {
            let (lock, _) = &*probe_state;
            let guard = lock.lock().ok()?;
            let mut snapshot = ActivePtyPidSnapshot::default();
            for target in &guard.targets {
                if let Some(pid) = target.shell_pid
                    && pid > 0
                {
                    snapshot.root_pids.insert(pid);
                    snapshot.session_by_root_pid.insert(pid, target.session_id);
                }
            }
            Some(snapshot)
        })
    }

    /// Lazily starts the background `QOS_CLASS_UTILITY` probe thread once at least one Session exists.
    fn ensure_probe_thread_started(&mut self) {
        if self.probe_thread.is_some() {
            return;
        }
        let probe_state = Arc::clone(&self.probe_state);
        let metadata_dirty = Arc::clone(&self.metadata_dirty);
        let wakeup = self.wakeup_signal.clone();
        match thread::Builder::new()
            .name("owo-mux-pty-probe".into())
            .spawn(move || run_pty_probe_loop(probe_state, metadata_dirty, wakeup))
        {
            Ok(handle) => {
                self.probe_thread = Some(handle);
            }
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, &format!("owo-mux failed to spawn local pty probe thread: {err}"));
            }
        }
    }

    /// Drains up to `max_chunks` or about `max_bytes` (overshooting by at most one chunk) from one Session channel, preserving inline ordering for non-output events.
    ///
    /// Returns `(drained_chunks, drained_bytes, hit_cap)`; `hit_cap` means events may remain queued.
    fn drain_session_channel(
        session_id: SessionId,
        rx: &Receiver<SessionOutputEvent>,
        max_chunks: usize,
        max_bytes: usize,
        out_events: &mut Vec<SessionOutputEvent>,
    ) -> (usize, usize, bool) {
        let mut drained_chunks = 0usize;
        let mut drained_bytes = 0usize;
        let mut coalesced_bytes: Option<Vec<u8>> = None;
        let mut hit_cap = false;

        while drained_chunks < max_chunks {
            match rx.try_recv() {
                Ok(SessionOutputEvent::Output { bytes, .. }) => {
                    drained_chunks += 1;
                    drained_bytes += bytes.len();
                    match &mut coalesced_bytes {
                        Some(buf) => buf.extend_from_slice(&bytes),
                        None => coalesced_bytes = Some(bytes),
                    }
                    if drained_bytes >= max_bytes {
                        hit_cap = true;
                        break;
                    }
                }
                Ok(other) => {
                    drained_chunks += 1;
                    if let Some(bytes) = coalesced_bytes.take() {
                        out_events.push(SessionOutputEvent::Output { session_id, bytes });
                    }
                    out_events.push(other);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if drained_chunks >= max_chunks {
            hit_cap = true;
        }

        if let Some(bytes) = coalesced_bytes {
            out_events.push(SessionOutputEvent::Output { session_id, bytes });
        }
        (drained_chunks, drained_bytes, hit_cap)
    }
}

impl SessionBackend for LocalPtySessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        if self.sessions.contains_key(&config.session_id) {
            return Err(CoreError::DuplicateSession(config.session_id));
        }

        // Resolve program, args, and working directory before opening a PTY (PROG-064).
        let mut shim_env = Vec::new();
        let (program, args, is_interactive_shell) = match config.program {
            Some(explicit_program) => {
                let trimmed = explicit_program.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::backend(
                        "spawn local pty",
                        "program cannot be empty",
                    ));
                }
                let interactive = is_interactive_shell_invocation(trimmed, &config.args);
                (trimmed.to_string(), config.args, interactive)
            }
            None => {
                let shell = Self::default_login_shell();
                let mut shell_args = config.args;
                if shell_args.is_empty() {
                    // Start as a login shell so PATH and CLI OAuth credentials match iTerm2.
                    shell_args.push("-l".to_string());
                }
                let interactive = is_interactive_shell_invocation(&shell, &shell_args);
                if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
                    shim_env = zsh_shim_env(&shell, Path::new(&home), std::env::var_os("ZDOTDIR"));
                }
                (shell, shell_args, interactive)
            }
        };

        let resolved_cwd = match config
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            Some(raw_dir) => {
                let home = std::env::var("HOME").ok();
                Some(expand_tilde_with_home(raw_dir, home.as_deref())?)
            }
            None => std::env::var("HOME")
                .ok()
                .filter(|home| !home.trim().is_empty()),
        };

        let pty_system = native_pty_system();
        let pty_pair = pty_system
            .openpty(to_pty_size(config.initial_size))
            .map_err(|err| CoreError::backend("open local pty", err.to_string()))?;

        // Acquire reader and writer before spawning the child so setup failures cannot leak a process.
        let mut reader = pty_pair
            .master
            .try_clone_reader()
            .map_err(|err| CoreError::backend("clone pty reader", err.to_string()))?;
        let mut writer = pty_pair
            .master
            .take_writer()
            .map_err(|err| CoreError::backend("take pty writer", err.to_string()))?;

        let mut command = CommandBuilder::new(program);
        for arg in args {
            command.arg(arg);
        }
        if let Some(dir) = resolved_cwd {
            command.cwd(dir);
        }
        for env_key in &self.scrubbed_env_vars {
            command.env_remove(env_key);
        }
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            command.env("LANG", DEFAULT_UTF8_LANG);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", DEFAULT_COLORTERM);
        command.env("TERM_PROGRAM", DEFAULT_TERM_PROGRAM);
        command.env(OWO_MUX_SESSION_ID_ENV, config.session_id.raw().to_string());
        for (key, value) in &config.extra_env {
            command.env(key, value);
        }
        for (key, value) in shim_env {
            command.env(key, value);
        }

        let mut child = pty_pair
            .slave
            .spawn_command(command)
            .map_err(|err| CoreError::backend("spawn local pty child", err.to_string()))?;
        let shell_pid = child.process_id();
        let killer = child.clone_killer();

        // Drop the slave handle in the parent so EOF fires cleanly when the child exits.
        drop(pty_pair.slave);

        let session_id = config.session_id;
        let shared_master: SharedMasterPty = Arc::new(Mutex::new(pty_pair.master));
        {
            let (lock, cvar) = &*self.probe_state;
            if let Ok(mut guard) = lock.lock() {
                guard.targets.push(ProbeTarget {
                    session_id,
                    master: Arc::clone(&shared_master),
                    shell_pid,
                    is_interactive_shell,
                    osc7_fresh_until: None,
                    osc7_cwd_authoritative: false,
                    warmup_until: Instant::now().checked_add(PROBE_WARMUP_DURATION),
                });
                guard.priority_session = Some(session_id);
                cvar.notify_one();
            }
        }

        let (output_tx, output_rx) =
            mpsc::sync_channel::<SessionOutputEvent>(MAX_QUEUED_CHUNKS_PER_SESSION);
        let (write_tx, write_rx) = mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_PTY_WRITES);
        let write_error_tx = self.lifecycle_tx.clone();
        let writer_wakeup = self.wakeup_signal.clone();
        let writer_thread = thread::Builder::new()
            .name(format!("owo-mux-pty-in-{}", session_id.raw()))
            .spawn(move || {
                apply_thread_qos(ThreadQosClass::UserInteractive);
                while let Ok(payload) = write_rx.recv() {
                    if let Err(err) = writer.write_all(&payload).and_then(|()| writer.flush()) {
                        let message = format!("write local pty failed: {err}");
                        owo_mux_core::log_session_error(
                            "LocalPtySessionBackend",
                            Some(session_id),
                            Some("local"),
                            &message,
                        );
                        let _ = write_error_tx.send(SessionOutputEvent::Error {
                            session_id,
                            message,
                        });
                        if let Some(signal) = &writer_wakeup {
                            signal.signal();
                        }
                        break;
                    }
                }
            });

        if let Err(err) = writer_thread {
            let _ = child.kill();
            let _ = child.wait();
            let (lock, _) = &*self.probe_state;
            if let Ok(mut guard) = lock.lock() {
                guard
                    .targets
                    .retain(|target| target.session_id != session_id);
            }
            return Err(CoreError::backend(
                "spawn pty writer thread",
                err.to_string(),
            ));
        }

        let is_active = Arc::new(AtomicBool::new(true));
        let reader_is_active = Arc::clone(&is_active);
        let reader_wakeup = self.wakeup_signal.clone();
        let reader_thread = thread::Builder::new()
            .name(format!("owo-mux-pty-out-{}", session_id.raw()))
            .spawn(move || {
                let mut current_active = reader_is_active.load(Ordering::Relaxed);
                apply_thread_qos(ThreadQosClass::for_active(current_active));
                let mut buffer = vec![0u8; PTY_READ_BUFFER_BYTES];
                loop {
                    let desired_active = reader_is_active.load(Ordering::Relaxed);
                    sync_thread_qos_for_active(desired_active, &mut current_active);
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if output_tx
                                .send(SessionOutputEvent::Output {
                                    session_id,
                                    bytes: buffer[..count].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                            if let Some(signal) = &reader_wakeup {
                                signal.signal();
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            // EIO on macOS PTY masters indicates the slave side closed cleanly.
                            if err.raw_os_error() != Some(POSIX_EIO_ERRNO) {
                                let message = err.to_string();
                                owo_mux_core::log_session_error(
                                    "LocalPtySessionBackend",
                                    Some(session_id),
                                    Some("local"),
                                    &message,
                                );
                                let _ = output_tx.send(SessionOutputEvent::Error {
                                    session_id,
                                    message,
                                });
                                if let Some(signal) = &reader_wakeup {
                                    signal.signal();
                                }
                            }
                            break;
                        }
                    }
                }

                match child.wait() {
                    Ok(status) => {
                        let raw_code = status.exit_code();
                        let exit_code = i32::try_from(raw_code).unwrap_or(1);
                        let _ = output_tx.send(SessionOutputEvent::Exited {
                            session_id,
                            exit_code: Some(exit_code),
                        });
                    }
                    Err(err) => {
                        let message = format!("wait for child exit failed: {err}");
                        owo_mux_core::log_session_error(
                            "LocalPtySessionBackend",
                            Some(session_id),
                            Some("local"),
                            &message,
                        );
                        let _ = output_tx.send(SessionOutputEvent::Error {
                            session_id,
                            message,
                        });
                    }
                }
                if let Some(signal) = &reader_wakeup {
                    signal.signal();
                }
            });

        if let Err(err) = reader_thread {
            drop(write_tx);
            let _ = killer.clone_killer().kill();
            let (lock, _) = &*self.probe_state;
            if let Ok(mut guard) = lock.lock() {
                guard
                    .targets
                    .retain(|target| target.session_id != session_id);
            }
            return Err(CoreError::backend(
                "spawn pty reader thread",
                err.to_string(),
            ));
        }

        self.ensure_probe_thread_started();

        self.sessions.insert(
            session_id,
            LiveLocalPtySession {
                master: shared_master,
                output_rx,
                write_tx,
                killer,
                is_active,
            },
        );

        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        match session.write_tx.try_send(bytes.to_vec()) {
            Ok(()) => {
                if bytes.contains(&b'\r') || bytes.contains(&b'\n') {
                    let (lock, cvar) = &*self.probe_state;
                    if let Ok(mut guard) = lock.lock() {
                        if let Some(target) = guard
                            .targets
                            .iter_mut()
                            .find(|target| target.session_id == session_id)
                        {
                            target.warmup_until = Instant::now().checked_add(PROBE_WARMUP_DURATION);
                        }
                        guard.priority_session = Some(session_id);
                        cvar.notify_one();
                    }
                }
                Ok(())
            }
            Err(TrySendError::Full(_)) => Err(CoreError::backend(
                "write local pty",
                "session input queue is full; process is not reading stdin",
            )),
            Err(TrySendError::Disconnected(_)) => Err(CoreError::backend(
                "write local pty",
                "session writer closed",
            )),
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        {
            let (lock, _) = &*self.probe_state;
            if let Ok(mut guard) = lock.lock() {
                guard.pending_redraw_restores.remove(&session_id);
            }
        }
        let master = session
            .master
            .lock()
            .map_err(|_| CoreError::backend("resize local pty", "pty master lock poisoned"))?;
        master
            .resize(to_pty_size(size))
            .map_err(|err| CoreError::backend("resize local pty", err.to_string()))
    }

    fn force_redraw_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let master_handle = {
            let session = self
                .sessions
                .get_mut(&session_id)
                .ok_or(CoreError::UnknownSession(session_id))?;
            Arc::clone(&session.master)
        };
        let mut scheduled_restore = None;
        let immediate_result = {
            let master = master_handle.lock().map_err(|_| {
                CoreError::backend("force redraw local pty", "pty master lock poisoned")
            })?;
            if let Some(bounce) = compute_redraw_bounce_size(size) {
                match master.resize(to_pty_size(bounce)) {
                    Ok(()) => {
                        scheduled_restore = Instant::now()
                            .checked_add(REDRAW_BOUNCE_RESTORE_DELAY)
                            .map(|restore_at| PendingRedrawRestore {
                                master: Arc::clone(&master_handle),
                                target_size: size,
                                restore_at,
                            });
                        if scheduled_restore.is_none() {
                            master.resize(to_pty_size(size)).map_err(|err| {
                                CoreError::backend("force redraw local pty", err.to_string())
                            })
                        } else {
                            Ok(())
                        }
                    }
                    Err(bounce_err) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, &format!("owo-mux local pty redraw bounce resize failed for {session_id}: {bounce_err}"));
                        master.resize(to_pty_size(size)).map_err(|err| {
                            CoreError::backend("force redraw local pty", err.to_string())
                        })
                    }
                }
            } else {
                master
                    .resize(to_pty_size(size))
                    .map_err(|err| CoreError::backend("force redraw local pty", err.to_string()))
            }
        };

        let (lock, cvar) = &*self.probe_state;
        if let Ok(mut guard) = lock.lock() {
            if let Some(pending) = scheduled_restore {
                guard.pending_redraw_restores.insert(session_id, pending);
            } else {
                guard.pending_redraw_restores.remove(&session_id);
            }
            if let Some(target) = guard
                .targets
                .iter_mut()
                .find(|target| target.session_id == session_id)
            {
                target.warmup_until = Instant::now().checked_add(PROBE_WARMUP_DURATION);
                target.osc7_fresh_until = None;
            }
            guard.priority_session = Some(session_id);
            cvar.notify_one();
        }
        immediate_result
    }

    fn refresh_metadata(&mut self) {
        let (lock, cvar) = &*self.probe_state;
        if let Ok(mut guard) = lock.lock() {
            for target in &mut guard.targets {
                target.osc7_fresh_until = None;
            }
            cvar.notify_one();
        }
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let mut session = self
            .sessions
            .remove(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        drop(session.write_tx);
        drop(session.output_rx);
        let kill_result = terminate_child(&mut *session.killer);
        {
            let (lock, cvar) = &*self.probe_state;
            if let Ok(mut guard) = lock.lock() {
                guard
                    .targets
                    .retain(|target| target.session_id != session_id);
                guard.cached_liveness.remove(&session_id);
                guard.cached_cwds.remove(&session_id);
                guard.cached_foreground_commands.remove(&session_id);
                guard.pending_redraw_restores.remove(&session_id);
                cvar.notify_one();
            }
        }
        kill_result
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized(None)
    }

    /// Drains the active Session first, then background Sessions round-robin; a one-chunk byte floor keeps them draining while the active one floods.
    fn poll_events_prioritized(
        &mut self,
        active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        self.poll_events_prioritized_with_secondary(active_session, None)
    }

    /// Drains the active Session (and optional secondary prioritized Session, such as a visible
    /// docked OwO Helper PTY) first on foreground QoS, then background Sessions round-robin; a
    /// one-chunk byte floor keeps each tier draining while another Session floods.
    fn poll_events_prioritized_with_secondary(
        &mut self,
        active_session: Option<SessionId>,
        secondary_active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        let mut events = Vec::new();
        let mut hit_any_cap = false;
        let mut prioritized_bytes = 0usize;
        let secondary_session = secondary_active_session.filter(|id| Some(*id) != active_session);

        for (&session_id, session) in &self.sessions {
            let is_prioritized =
                active_session == Some(session_id) || secondary_session == Some(session_id);
            session.is_active.store(is_prioritized, Ordering::Relaxed);
        }

        for prioritized_id in [active_session, secondary_session].into_iter().flatten() {
            if let Some(session) = self.sessions.get(&prioritized_id) {
                // Clamp remaining foreground budget to at least one PTY read chunk so a flooding active session never starves Helper.
                let byte_budget = MAX_OUTPUT_BYTES_PER_POLL
                    .saturating_sub(prioritized_bytes)
                    .max(PTY_READ_BUFFER_BYTES);
                let (_, drained_bytes, capped) = Self::drain_session_channel(
                    prioritized_id,
                    &session.output_rx,
                    MAX_ACTIVE_CHUNKS_PER_POLL,
                    byte_budget,
                    &mut events,
                );
                // Saturate accumulated foreground byte count so per-poll accounting never wraps.
                prioritized_bytes = prioritized_bytes.saturating_add(drained_bytes);
                hit_any_cap |= capped;
            }
        }

        let has_active = active_session.is_some_and(|id| self.sessions.contains_key(&id));
        let has_secondary = secondary_session.is_some_and(|id| self.sessions.contains_key(&id));
        let prioritized_count = usize::from(has_active) + usize::from(has_secondary);
        // Clamp background session count to zero if prioritized IDs ever exceed map size.
        let bg_count = self.sessions.len().saturating_sub(prioritized_count);
        if let Some(per_session_raw) = MAX_BACKGROUND_CHUNKS_PER_POLL.checked_div(bg_count) {
            let start = self.bg_poll_cursor % bg_count;
            self.bg_poll_cursor = self.bg_poll_cursor.wrapping_add(1);
            let mut remaining = MAX_BACKGROUND_CHUNKS_PER_POLL;
            let per_session_budget = per_session_raw.max(1);
            let mut remaining_bytes = MAX_OUTPUT_BYTES_PER_POLL
                .saturating_sub(prioritized_bytes)
                .max(PTY_READ_BUFFER_BYTES);

            let bg_iter = self
                .sessions
                .iter()
                .filter(|&(&id, _)| Some(id) != active_session && Some(id) != secondary_session);
            for (&session_id, session) in bg_iter.clone().skip(start).chain(bg_iter.take(start)) {
                if remaining == 0 || remaining_bytes == 0 {
                    hit_any_cap = true;
                    break;
                }
                let budget = remaining.min(per_session_budget);
                let (drained, drained_bytes, capped) = Self::drain_session_channel(
                    session_id,
                    &session.output_rx,
                    budget,
                    remaining_bytes,
                    &mut events,
                );
                remaining = remaining.saturating_sub(drained);
                remaining_bytes = remaining_bytes.saturating_sub(drained_bytes);
                hit_any_cap |= capped;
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

    fn notify_osc7_working_directory(
        &mut self,
        session_id: SessionId,
        working_directory: &str,
        _now_ms: u64,
    ) {
        let (lock, _) = &*self.probe_state;
        if let Ok(mut guard) = lock.lock()
            && let Some(target) = guard
                .targets
                .iter_mut()
                .find(|target| target.session_id == session_id)
        {
            target.osc7_fresh_until = Instant::now().checked_add(OSC7_CWD_FRESHNESS_WINDOW);
            target.osc7_cwd_authoritative = true;
            guard
                .cached_cwds
                .insert(session_id, working_directory.to_string());
        }
    }

    fn tracks_metadata_dirty(&self) -> bool {
        true
    }

    fn take_metadata_dirty(&mut self) -> bool {
        self.metadata_dirty.swap(false, Ordering::AcqRel)
    }

    fn session_metadata_snapshot(&self, session_id: SessionId) -> SessionMetadataSnapshot {
        let (lock, _) = &*self.probe_state;
        let Ok(guard) = lock.lock() else {
            return SessionMetadataSnapshot::default();
        };
        #[cfg(unix)]
        let liveness = guard.cached_liveness.get(&session_id).copied();
        #[cfg(not(unix))]
        let liveness = None;
        #[cfg(target_os = "macos")]
        let working_directory = guard.cached_cwds.get(&session_id).cloned();
        #[cfg(not(target_os = "macos"))]
        let working_directory = None;
        #[cfg(target_os = "macos")]
        let foreground_command = guard.cached_foreground_commands.get(&session_id).cloned();
        #[cfg(not(target_os = "macos"))]
        let foreground_command = None;
        SessionMetadataSnapshot {
            liveness,
            working_directory,
            foreground_command,
            pane_title: None,
        }
    }

    #[cfg(unix)]
    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        let (lock, _) = &*self.probe_state;
        lock.lock()
            .ok()
            .and_then(|guard| guard.cached_liveness.get(&session_id).copied())
    }

    #[cfg(target_os = "macos")]
    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        let (lock, _) = &*self.probe_state;
        lock.lock()
            .ok()
            .and_then(|guard| guard.cached_cwds.get(&session_id).cloned())
    }

    #[cfg(target_os = "macos")]
    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        let (lock, _) = &*self.probe_state;
        lock.lock()
            .ok()
            .and_then(|guard| guard.cached_foreground_commands.get(&session_id).cloned())
    }
}

impl Drop for LocalPtySessionBackend {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.probe_state;
            let mut guard = match lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.shutdown = true;
            guard.targets.clear();
            guard.priority_session = None;
            guard.pending_redraw_restores.clear();
            cvar.notify_all();
        }
        if let Some(handle) = self.probe_thread.take()
            && handle.join().is_err()
        {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, "owo-mux local pty probe thread panicked on shutdown");
        }
        for (session_id, mut session) in std::mem::take(&mut self.sessions) {
            drop(session.write_tx);
            drop(session.output_rx);
            if let Err(err) = terminate_child(&mut *session.killer) {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, &format!("owo-mux failed to terminate local session {session_id}: {err}"));
            }
        }
    }
}

/// Output returned by one background local PTY OS probe pass (`tcgetpgrp` + `proc_name` + `proc_pidinfo`).
struct ProbeResult {
    /// Session identifier that was probed.
    session_id: SessionId,
    /// Probed Layer 2 foreground job liveness, when available.
    liveness: Option<SessionProcessLiveness>,
    /// Probed current working directory, when available and not suppressed by fresh OSC 7.
    cwd: Option<String>,
    /// Probed foreground process group executable name (`proc_name(tcgetpgrp)`), when available.
    foreground_command: Option<String>,
}

/// Snapshot of one local PTY probe target cloned outside `PtyProbeState` so OS syscalls never hold the registry mutex.
struct ProbeSnapshot {
    /// Session identifier being probed.
    session_id: SessionId,
    /// Shared master PTY handle queried with `tcgetpgrp`.
    master: SharedMasterPty,
    /// Login shell or child PID used as fallback for cwd and interactive shell checks.
    shell_pid: Option<u32>,
    /// Whether interactive shell job-control heuristics apply.
    is_interactive_shell: bool,
    /// When `true`, skips `proc_pidinfo` cwd lookup because a recent OSC 7 update is authoritative.
    skip_cwd: bool,
    /// When `true`, skips `proc_pidinfo` cwd lookup whenever `foreground_command` is a remote transport.
    osc7_cwd_authoritative: bool,
}

/// Builds a lock-free `ProbeSnapshot` for `target` at `now` given `cached_cwds`.
fn snapshot_probe_target(
    target: &ProbeTarget,
    cached_cwds: &HashMap<SessionId, String>,
    now: Instant,
) -> ProbeSnapshot {
    let has_cached_cwd = cached_cwds.contains_key(&target.session_id);
    let skip_cwd = has_cached_cwd && target.osc7_fresh_until.is_some_and(|until| now < until);
    let osc7_cwd_authoritative = has_cached_cwd && target.osc7_cwd_authoritative;
    ProbeSnapshot {
        session_id: target.session_id,
        master: Arc::clone(&target.master),
        shell_pid: target.shell_pid,
        is_interactive_shell: target.is_interactive_shell,
        skip_cwd,
        osc7_cwd_authoritative,
    }
}

/// Applies one background OS probe result into `state`, returning `true` when cached metadata changed.
fn apply_probe_result(state: &mut PtyProbeState, result: ProbeResult) -> bool {
    let ProbeResult {
        session_id,
        liveness: probed_liveness,
        cwd: probed_cwd,
        foreground_command: probed_cmd,
    } = result;

    let Some(target_idx) = state
        .targets
        .iter()
        .position(|entry| entry.session_id == session_id)
    else {
        return false;
    };

    let mut changed = false;
    if let Some(liveness) = probed_liveness
        && state.cached_liveness.get(&session_id).copied() != Some(liveness)
    {
        state.cached_liveness.insert(session_id, liveness);
        changed = true;
    }

    let remote_transport_active = probed_cmd
        .as_deref()
        .is_some_and(is_remote_transport_command);
    let preserve_osc7_cwd = remote_transport_active
        && state.targets[target_idx].osc7_cwd_authoritative
        && state.cached_cwds.contains_key(&session_id);

    if let Some(dir) = probed_cwd
        && !preserve_osc7_cwd
    {
        if state.cached_cwds.get(&session_id).map(String::as_str) != Some(dir.as_str()) {
            state.cached_cwds.insert(session_id, dir);
            changed = true;
        }
        if !remote_transport_active {
            state.targets[target_idx].osc7_cwd_authoritative = false;
        }
    }

    match probed_cmd {
        Some(cmd) => {
            if state
                .cached_foreground_commands
                .get(&session_id)
                .map(String::as_str)
                != Some(cmd.as_str())
            {
                state.cached_foreground_commands.insert(session_id, cmd);
                changed = true;
            }
        }
        None if probed_liveness.is_some_and(|liveness| !liveness.foreground_job_active)
            && state
                .cached_foreground_commands
                .remove(&session_id)
                .is_some() =>
        {
            changed = true;
        }
        None => {}
    }

    changed
}

/// Background `QOS_CLASS_UTILITY` loop running staggered active probes and 1 Hz batched idle sweeps off the GPUI main thread.
/// Due redraw restores run under `probe_state`, so a `resize_session` either cancels one or lands after it.
fn run_pty_probe_loop(
    probe_state: Arc<(Mutex<PtyProbeState>, Condvar)>,
    metadata_dirty: Arc<AtomicBool>,
    wakeup: Option<WakeupSignal>,
) {
    apply_thread_qos(ThreadQosClass::Utility);
    let (lock, cvar) = &*probe_state;
    let mut round_robin_cursor = 0usize;
    let mut next_probe_at = Instant::now();

    loop {
        let (restore_guard, due_restores, batch) = {
            let mut guard = match lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            while guard.targets.is_empty()
                && guard.pending_redraw_restores.is_empty()
                && !guard.shutdown
            {
                guard = match cvar.wait(guard) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if guard.shutdown {
                return;
            }

            let now = Instant::now();
            let due_ids: Vec<SessionId> = guard
                .pending_redraw_restores
                .iter()
                .filter(|(_, pending)| pending.restore_at <= now)
                .map(|(&session_id, _)| session_id)
                .collect();
            let due_restores: Vec<(SessionId, PendingRedrawRestore)> = due_ids
                .into_iter()
                .filter_map(|session_id| {
                    guard
                        .pending_redraw_restores
                        .remove(&session_id)
                        .map(|pending| (session_id, pending))
                })
                .collect();

            let priority_session = guard.priority_session.take();
            let count = guard.targets.len();
            let should_probe = count > 0 && (priority_session.is_some() || now >= next_probe_at);
            let batch = if should_probe {
                let any_active_or_warming = guard.targets.iter().any(|entry| {
                    entry.warmup_until.is_some_and(|until| now < until)
                        || guard
                            .cached_liveness
                            .get(&entry.session_id)
                            .is_some_and(|liveness| liveness.foreground_job_active)
                });

                let (batch, sleep_after) = if let Some(priority_id) = priority_session
                    && let Some(target) = guard
                        .targets
                        .iter()
                        .find(|entry| entry.session_id == priority_id)
                {
                    let snapshot = snapshot_probe_target(target, &guard.cached_cwds, now);
                    let divisor = u32::try_from(count).unwrap_or(u32::MAX).max(1);
                    let sleep_after = if any_active_or_warming {
                        (PROBE_ACTIVE_INTERVAL / divisor).max(PROBE_MIN_STAGGER_SLICE)
                    } else {
                        PROBE_IDLE_INTERVAL
                    };
                    (vec![snapshot], sleep_after)
                } else if any_active_or_warming {
                    let index = round_robin_cursor % count;
                    round_robin_cursor = round_robin_cursor.wrapping_add(1);
                    let snapshot =
                        snapshot_probe_target(&guard.targets[index], &guard.cached_cwds, now);
                    let divisor = u32::try_from(count).unwrap_or(u32::MAX).max(1);
                    let sleep_after =
                        (PROBE_ACTIVE_INTERVAL / divisor).max(PROBE_MIN_STAGGER_SLICE);
                    (vec![snapshot], sleep_after)
                } else {
                    // Probe all idle Sessions in a single 1 Hz wakeup so N idle Sessions never multiply timer wakeups.
                    let batch: Vec<ProbeSnapshot> = guard
                        .targets
                        .iter()
                        .map(|target| snapshot_probe_target(target, &guard.cached_cwds, now))
                        .collect();
                    (batch, PROBE_IDLE_INTERVAL)
                };
                next_probe_at = now.checked_add(sleep_after).unwrap_or(now);
                batch
            } else {
                Vec::new()
            };

            (guard, due_restores, batch)
        };

        for (session_id, restore) in due_restores {
            match restore.master.lock() {
                Ok(master) => {
                    if let Err(err) = master.resize(to_pty_size(restore.target_size)) {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, &format!("owo-mux local pty redraw restore resize failed for {session_id}: {err}"));
                    }
                }
                Err(_) => {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "local_pty", None, None, &format!("owo-mux local pty redraw restore skipped for {session_id}: pty master lock poisoned"));
                }
            }
        }
        drop(restore_guard);

        if !batch.is_empty() {
            let results: Vec<ProbeResult> = batch.iter().map(probe_single_pty_target).collect();

            let mut changed = false;
            {
                let mut guard = match lock.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if guard.shutdown {
                    return;
                }
                for result in results {
                    if apply_probe_result(&mut guard, result) {
                        changed = true;
                    }
                }
            }

            if changed {
                metadata_dirty.store(true, Ordering::Release);
                if let Some(signal) = &wakeup {
                    signal.signal();
                }
            }
        }

        let guard = match lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.priority_session.is_none() && !guard.shutdown {
            let now = Instant::now();
            let earliest_restore = guard
                .pending_redraw_restores
                .values()
                .map(|pending| pending.restore_at)
                .min();
            let wake_at = match (guard.targets.is_empty(), earliest_restore) {
                (true, Some(restore_at)) => Some(restore_at),
                (true, None) => None,
                (false, Some(restore_at)) => Some(restore_at.min(next_probe_at)),
                (false, None) => Some(next_probe_at),
            };
            if let Some(wake_at) = wake_at {
                let wait = wake_at.saturating_duration_since(now);
                if !wait.is_zero() {
                    let _ = cvar.wait_timeout(guard, wait);
                }
            }
        }
    }
}

/// Performs `tcgetpgrp`, optional `proc_name`, and optional `proc_pidinfo` for one local PTY Session off the main thread.
fn probe_single_pty_target(snapshot: &ProbeSnapshot) -> ProbeResult {
    #[cfg(unix)]
    let foreground_pgid = snapshot
        .master
        .lock()
        .ok()
        .and_then(|master| master.process_group_leader())
        .filter(|&pid| pid > 0);

    #[cfg(target_os = "macos")]
    let foreground_command = foreground_pgid.and_then(macos_proc::process_name);

    #[cfg(not(target_os = "macos"))]
    let foreground_command: Option<String> = None;

    #[cfg(unix)]
    let liveness = {
        let fg_u32 = foreground_pgid.and_then(|pid| u32::try_from(pid).ok());
        let foreground_job_active = if snapshot.is_interactive_shell {
            fg_u32.is_some_and(|pgid| {
                if snapshot.shell_pid.is_none_or(|shell_pid| pgid != shell_pid) {
                    return true;
                }
                foreground_command
                    .as_deref()
                    .is_some_and(|name| !is_idle_shell_command(name))
            })
        } else {
            fg_u32.is_some()
        };
        Some(SessionProcessLiveness {
            foreground_job_active,
        })
    };

    #[cfg(not(unix))]
    let liveness = None;

    #[cfg(target_os = "macos")]
    let cwd = if snapshot.skip_cwd
        || (snapshot.osc7_cwd_authoritative
            && foreground_command
                .as_deref()
                .is_some_and(is_remote_transport_command))
    {
        None
    } else {
        let mut resolved = foreground_pgid.and_then(macos_proc::process_working_directory);
        if resolved.is_none() {
            let shell_pid = snapshot
                .shell_pid
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|&pid| pid > 0);
            if shell_pid != foreground_pgid
                && let Some(pid) = shell_pid
            {
                resolved = macos_proc::process_working_directory(pid);
            }
        }
        resolved
    };

    #[cfg(not(target_os = "macos"))]
    let cwd = None;

    ProbeResult {
        session_id: snapshot.session_id,
        liveness,
        cwd,
        foreground_command,
    }
}

fn expand_tilde_with_home(raw: &str, home: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let suffix = if trimmed == "~" {
        Some("")
    } else {
        trimmed.strip_prefix("~/")
    };
    let Some(rest) = suffix else {
        return Ok(trimmed.to_string());
    };
    let resolved_home = home
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set",
            )
        })?;
    let trimmed_rest = rest.trim_start_matches('/');
    if trimmed_rest.is_empty() {
        Ok(resolved_home.to_string())
    } else {
        let joined = std::path::Path::new(resolved_home).join(trimmed_rest);
        Ok(joined.to_string_lossy().into_owned())
    }
}

/// Returns `true` when `command` is a remote shell transport (`ssh`, `slogin`, `mosh-client`, `telnet`).
fn is_remote_transport_command(command: &str) -> bool {
    let basename = command
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('-');
    REMOTE_TRANSPORT_COMMANDS
        .iter()
        .any(|&name| basename.eq_ignore_ascii_case(name))
}

/// Returns `true` when `program` is a known shell invoked interactively (including `-i -c` wrappers) where POSIX job control applies.
fn is_interactive_shell_invocation(program: &str, args: &[String]) -> bool {
    let basename = program.rsplit('/').next().unwrap_or(program);
    if !INTERACTIVE_SHELL_COMMANDS.contains(&basename) {
        return false;
    }
    let mut has_c_flag = false;
    let mut has_i_flag = false;
    let mut has_positional_script = false;
    let mut skip_next_option_value = false;

    for (index, arg) in args.iter().enumerate() {
        if skip_next_option_value {
            skip_next_option_value = false;
            continue;
        }
        if arg == "--" {
            // Any argument following `--` when `-c` was not given is a script file path.
            has_positional_script = index + 1 < args.len();
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            has_positional_script = true;
            break;
        }
        if arg == "--interactive" {
            has_i_flag = true;
            continue;
        }
        if arg == "--command" {
            has_c_flag = true;
            skip_next_option_value = true;
            continue;
        }
        if arg.starts_with("--") {
            continue;
        }
        let flags = &arg.as_bytes()[1..];
        for (flag_idx, &flag) in flags.iter().enumerate() {
            match flag {
                b'i' => has_i_flag = true,
                b'c' => has_c_flag = true,
                b'o' => {
                    // `-o` takes an option name either attached (`-onoclobber`) or as the next arg.
                    if flag_idx + 1 == flags.len() {
                        skip_next_option_value = true;
                    }
                    break;
                }
                _ => {}
            }
        }
    }

    // Plain login shells (`zsh -l`) and interactive command/script invocations (`zsh -lic "..."`,
    // `zsh -lc -i "..."`) enable POSIX job control so `tcgetpgrp` tracks foreground jobs accurately.
    has_i_flag || (!has_c_flag && !has_positional_script)
}

/// Terminates a child process via `killer`, treating `ESRCH` (already exited) as success.
fn terminate_child(killer: &mut dyn ChildKiller) -> Result<(), CoreError> {
    match killer.kill() {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(POSIX_ESRCH_ERRNO) => Ok(()),
        Err(err) => Err(CoreError::backend(
            "terminate local pty child",
            err.to_string(),
        )),
    }
}

/// Converts a core `TerminalSize` into a POSIX `portable_pty::PtySize`, saturating pixel dimensions to `u16::MAX`.
fn to_pty_size(size: TerminalSize) -> PtySize {
    // Clamp pixel dimensions to u16::MAX because POSIX winsize stores pixel fields as u16.
    let pixel_width = u16::try_from(u32::from(size.cols()).saturating_mul(size.cell_width_px()))
        .unwrap_or(u16::MAX);
    let pixel_height = u16::try_from(u32::from(size.rows()).saturating_mul(size.cell_height_px()))
        .unwrap_or(u16::MAX);
    PtySize {
        rows: size.rows(),
        cols: size.cols(),
        pixel_width,
        pixel_height,
    }
}

#[cfg(target_os = "macos")]
mod macos_proc {
    use std::ffi::{c_int, c_void};
    use std::mem::size_of;

    /// `PROC_PIDVNODEPATHINFO` flavor constant from macOS `<sys/proc_info.h>`.
    const PROC_PIDVNODEPATHINFO: c_int = 9;
    /// `MAXPATHLEN` (`PATH_MAX`) byte buffer length from macOS `<sys/param.h>`.
    const MACOS_MAXPATHLEN: usize = 1024;
    /// Buffer length for macOS `proc_name` (`2 * MAXCOMLEN` = 32 is sufficient; 256 gives headroom).
    const MACOS_PROC_NAME_BUF_LEN: usize = 256;
    /// Expected ABI byte size of `struct proc_vnodepathinfo` on 64-bit macOS.
    const EXPECTED_PROC_VNODEPATHINFO_BYTES: usize = 2352;

    /// macOS `<sys/proc_info.h>` `struct vinfo_stat` ABI layout embedded inside `VNodeInfo`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VInfoStat {
        vst_dev: u32,
        vst_mode: u16,
        vst_nlink: u16,
        vst_ino: u64,
        vst_uid: u32,
        vst_gid: u32,
        vst_atime: i64,
        vst_atimensec: i64,
        vst_mtime: i64,
        vst_mtimensec: i64,
        vst_ctime: i64,
        vst_ctimensec: i64,
        vst_birthtime: i64,
        vst_birthtimensec: i64,
        vst_size: i64,
        vst_blocks: i64,
        vst_blksize: i32,
        vst_flags: u32,
        vst_gen: u32,
        vst_rdev: u32,
        vst_qspare: [i64; 2],
    }

    /// macOS `<sys/proc_info.h>` `struct vnode_info` ABI layout embedded inside `VNodeInfoPath`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VNodeInfo {
        vi_stat: VInfoStat,
        vi_type: c_int,
        vi_pad: c_int,
        vi_fsid: [i32; 2],
    }

    /// macOS `<sys/proc_info.h>` `struct vnode_info_path` holding vnode metadata and a NUL-terminated path buffer.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VNodeInfoPath {
        vip_vi: VNodeInfo,
        vip_path: [u8; MACOS_MAXPATHLEN],
    }

    /// macOS `<sys/proc_info.h>` `struct proc_vnodepathinfo` returned by `proc_pidinfo(PROC_PIDVNODEPATHINFO)`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcVNodePathInfo {
        /// Current working directory vnode and path for the queried process.
        pvi_cdir: VNodeInfoPath,
        /// Root directory vnode and path for the queried process.
        pvi_rdir: VNodeInfoPath,
    }

    const _: () = assert!(size_of::<ProcVNodePathInfo>() == EXPECTED_PROC_VNODEPATHINFO_BYTES);

    // SAFETY: Signatures match Apple's macOS SDK header `<libproc.h>`.
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;

        fn proc_name(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    }

    /// Queries the live executable name of `pid` via macOS `proc_name`.
    pub(super) fn process_name(pid: i32) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        let mut buffer = [0_u8; MACOS_PROC_NAME_BUF_LEN];
        let buffer_size = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `buffer` is valid writable storage of length `buffer_size`.
        let written = unsafe { proc_name(pid, buffer.as_mut_ptr().cast::<c_void>(), buffer_size) };
        if written <= 0 {
            return None;
        }
        let len = usize::try_from(written).ok()?.min(buffer.len());
        let nul_pos = buffer[..len]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(len);
        if nul_pos == 0 {
            return None;
        }
        std::str::from_utf8(&buffer[..nul_pos])
            .ok()
            .filter(|name| !name.is_empty())
            .map(ToString::to_string)
    }

    /// Queries the live current working directory of `pid` via macOS `proc_pidinfo(PROC_PIDVNODEPATHINFO)`.
    pub(super) fn process_working_directory(pid: i32) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        // SAFETY: `ProcVNodePathInfo` is a `#[repr(C)]` POD struct of integer/byte fields where all-zeros is valid.
        let mut info: ProcVNodePathInfo = unsafe { std::mem::zeroed() };
        let buffer_size = c_int::try_from(size_of::<ProcVNodePathInfo>()).ok()?;
        // SAFETY: `info` is valid, properly aligned, and `buffer_size` equals `size_of::<ProcVNodePathInfo>()`.
        let written = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut ProcVNodePathInfo).cast::<c_void>(),
                buffer_size,
            )
        };
        if written != buffer_size {
            return None;
        }
        let raw_bytes = &info.pvi_cdir.vip_path;
        let nul_pos = raw_bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(raw_bytes.len());
        if nul_pos == 0 {
            return None;
        }
        std::str::from_utf8(&raw_bytes[..nul_pos])
            .ok()
            .filter(|path| !path.is_empty())
            .map(ToString::to_string)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::SyncSender;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use portable_pty::{ChildKiller, PtySize, native_pty_system};

    use super::{
        LiveLocalPtySession, LocalPtySessionBackend, MAX_OUTPUT_BYTES_PER_POLL,
        MAX_QUEUED_CHUNKS_PER_SESSION, OSC7_CWD_FRESHNESS_WINDOW, PTY_READ_BUFFER_BYTES,
        ProbeResult, ProbeTarget, PtyProbeState, apply_probe_result, expand_tilde_with_home,
        is_interactive_shell_invocation, is_remote_transport_command, snapshot_probe_target,
    };
    use owo_mux_core::{
        CoreError, SessionBackend, SessionId, SessionOutputEvent, SessionProcessLiveness,
    };

    #[test]
    fn drain_session_channel_preserves_order_and_never_strands_exited_after_error()
    -> Result<(), CoreError> {
        let session_id = SessionId::new(7);
        let (tx, rx) = mpsc::sync_channel::<SessionOutputEvent>(8);
        tx.send(SessionOutputEvent::Output {
            session_id,
            bytes: b"hello ".to_vec(),
        })
        .map_err(|err| CoreError::backend("send output 1", err.to_string()))?;
        tx.send(SessionOutputEvent::Output {
            session_id,
            bytes: b"world".to_vec(),
        })
        .map_err(|err| CoreError::backend("send output 2", err.to_string()))?;
        tx.send(SessionOutputEvent::Error {
            session_id,
            message: "transient read failure".into(),
        })
        .map_err(|err| CoreError::backend("send error", err.to_string()))?;
        tx.send(SessionOutputEvent::Exited {
            session_id,
            exit_code: Some(1),
        })
        .map_err(|err| CoreError::backend("send exit", err.to_string()))?;

        let mut events = Vec::new();
        let (drained, _, hit_cap) = LocalPtySessionBackend::drain_session_channel(
            session_id,
            &rx,
            16,
            MAX_OUTPUT_BYTES_PER_POLL,
            &mut events,
        );
        assert_eq!(drained, 4);
        assert!(!hit_cap);
        assert_eq!(
            events,
            vec![
                SessionOutputEvent::Output {
                    session_id,
                    bytes: b"hello world".to_vec(),
                },
                SessionOutputEvent::Error {
                    session_id,
                    message: "transient read failure".into(),
                },
                SessionOutputEvent::Exited {
                    session_id,
                    exit_code: Some(1),
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn drain_session_channel_splits_ten_mib_burst_across_budgeted_polls_in_order()
    -> Result<(), CoreError> {
        let session_id = SessionId::new(9);
        let (tx, rx) = mpsc::channel::<SessionOutputEvent>();
        let burst: Vec<u8> = (0..=250u8).cycle().take(10 * 1024 * 1024).collect();
        for chunk in burst.chunks(PTY_READ_BUFFER_BYTES) {
            tx.send(SessionOutputEvent::Output {
                session_id,
                bytes: chunk.to_vec(),
            })
            .map_err(|err| CoreError::backend("send burst chunk", err.to_string()))?;
        }

        let mut received = Vec::new();
        let mut polls = 0usize;
        loop {
            let mut events = Vec::new();
            let (_, drained_bytes, hit_cap) = LocalPtySessionBackend::drain_session_channel(
                session_id,
                &rx,
                usize::MAX,
                MAX_OUTPUT_BYTES_PER_POLL,
                &mut events,
            );
            if drained_bytes == 0 {
                break;
            }
            polls += 1;
            assert!(drained_bytes <= MAX_OUTPUT_BYTES_PER_POLL);
            for event in events {
                if let SessionOutputEvent::Output { bytes, .. } = event {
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
        assert_eq!(polls, burst.len().div_ceil(MAX_OUTPUT_BYTES_PER_POLL));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn notify_osc7_working_directory_updates_cached_cwd_immediately() -> Result<(), CoreError> {
        let mut backend = LocalPtySessionBackend::new();
        let session_id = SessionId::new(42);
        let config = owo_mux_core::SessionSpawnConfig {
            session_id,
            host_id: owo_mux_core::HostId::new("local"),
            title: None,
            program: Some("/bin/sleep".into()),
            args: vec!["5".into()],
            working_directory: None,
            initial_size: owo_mux_core::TerminalSize::new(80, 24, 8, 16)?,
            extra_env: Default::default(),
        };
        backend.spawn_session(config)?;

        backend.notify_osc7_working_directory(session_id, "/tmp/osc7-authoritative", 1_000);
        assert!(backend.tracks_metadata_dirty());
        assert_eq!(
            backend.session_working_directory(session_id).as_deref(),
            Some("/tmp/osc7-authoritative")
        );
        let snapshot = backend.session_metadata_snapshot(session_id);
        assert_eq!(
            snapshot.working_directory.as_deref(),
            Some("/tmp/osc7-authoritative")
        );
        assert_eq!(snapshot.pane_title, None);

        backend.close_session(session_id)?;
        Ok(())
    }

    #[test]
    fn expand_tilde_with_home_handles_bare_subpath_named_user_and_missing_home()
    -> Result<(), CoreError> {
        assert_eq!(
            expand_tilde_with_home("~", Some("/home/devbox"))?,
            "/home/devbox"
        );
        assert_eq!(
            expand_tilde_with_home("~/", Some("/home/devbox"))?,
            "/home/devbox"
        );
        assert_eq!(
            expand_tilde_with_home("~/Office/owo-mux", Some("/home/devbox/"))?,
            "/home/devbox/Office/owo-mux"
        );
        assert_eq!(
            expand_tilde_with_home("~alice/work", Some("/home/devbox"))?,
            "~alice/work"
        );
        assert_eq!(expand_tilde_with_home("/workspace", None)?, "/workspace");
        assert_eq!(
            expand_tilde_with_home("~", None),
            Err(CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set"
            ))
        );
        assert_eq!(
            expand_tilde_with_home("~/Office", Some("   ")),
            Err(CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set"
            ))
        );
        Ok(())
    }

    #[test]
    fn is_interactive_shell_invocation_distinguishes_lic_wrappers_from_non_interactive_c() {
        assert!(is_interactive_shell_invocation("/bin/zsh", &["-l".into()]));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lic".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-i".into(), "-c".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lc".into(), "-i".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-c".into(), "-i".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-onoclobber".into(), "-l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-l".into(), "--".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-i".into(), "script.sh".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["script.sh".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["-l".into(), "--".into(), "-c".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/sh",
            &["-c".into(), "/bin/sleep 1".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lc".into(), "echo hi".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/usr/bin/env",
            &["-i".into()]
        ));
    }

    #[test]
    fn local_pty_scrubs_base_env_vars_and_configured_agent_profile_env_vars()
    -> Result<(), CoreError> {
        let registry = owo_mux_core::AgentRegistry::parse_toml(
            r#"
[agents.mybot]
command = "mybot"
scrub_env = ["MYBOT_SESSION_TOKEN", "TMUX"]
"#,
        )?;
        let scrub_vars = registry.all_scrub_env_vars();
        for base in owo_mux_core::BASE_SCRUBBED_PARENT_ENV_VARS {
            assert!(
                scrub_vars.iter().any(|entry| entry == base),
                "missing universal base env scrub {base}"
            );
        }
        assert!(
            !owo_mux_core::BASE_SCRUBBED_PARENT_ENV_VARS.contains(&"CLAUDECODE"),
            "base env scrub list must not hardcode CLAUDECODE"
        );
        assert!(scrub_vars.iter().any(|entry| entry == "CLAUDECODE"));
        assert!(
            scrub_vars
                .iter()
                .any(|entry| entry == "MYBOT_SESSION_TOKEN")
        );
        assert_eq!(
            scrub_vars
                .iter()
                .filter(|entry| entry.as_str() == "TMUX")
                .count(),
            1
        );

        let backend = LocalPtySessionBackend::with_wakeup_and_scrub_env(None, scrub_vars.clone());
        assert_eq!(backend.scrubbed_env_vars(), scrub_vars.as_slice());
        Ok(())
    }

    #[test]
    fn is_remote_transport_command_matches_known_transports_case_insensitively() {
        for transport in [
            "ssh",
            "SSH",
            "/usr/bin/ssh",
            "slogin",
            "/usr/local/bin/SLOGIN",
            "mosh-client",
            "Mosh-Client",
            "/opt/homebrew/bin/mosh-client",
            "telnet",
            "TELNET",
            " -ssh ",
        ] {
            assert!(
                is_remote_transport_command(transport),
                "expected {transport:?} to match remote transport"
            );
        }
        for local_cmd in [
            "",
            "   ",
            "zsh",
            "/bin/zsh",
            "bash",
            "ssh-agent",
            "sshd",
            "mosh-server",
            "vim",
        ] {
            assert!(
                !is_remote_transport_command(local_cmd),
                "expected {local_cmd:?} not to match remote transport"
            );
        }
    }

    fn make_test_probe_target(session_id: SessionId) -> Result<ProbeTarget, CoreError> {
        let pair = native_pty_system()
            .openpty(PtySize::default())
            .map_err(|err| CoreError::backend("open test pty", err.to_string()))?;
        Ok(ProbeTarget {
            session_id,
            master: Arc::new(Mutex::new(pair.master)),
            shell_pid: Some(1234),
            is_interactive_shell: true,
            osc7_fresh_until: None,
            osc7_cwd_authoritative: false,
            warmup_until: None,
        })
    }

    #[test]
    fn osc7_cwd_is_preserved_past_freshness_window_while_remote_transport_is_foreground()
    -> Result<(), CoreError> {
        let session_id = SessionId::new(505);
        let mut state = PtyProbeState::default();
        let mut target = make_test_probe_target(session_id)?;
        let osc7_at = Instant::now();
        target.osc7_fresh_until = osc7_at.checked_add(OSC7_CWD_FRESHNESS_WINDOW);
        target.osc7_cwd_authoritative = true;
        state.targets.push(target);
        state
            .cached_cwds
            .insert(session_id, "/home/remote/project".into());

        let after_window = osc7_at + OSC7_CWD_FRESHNESS_WINDOW + Duration::from_secs(5);
        let snapshot = snapshot_probe_target(&state.targets[0], &state.cached_cwds, after_window);
        assert!(
            !snapshot.skip_cwd,
            "freshness window has expired so skip_cwd should be false"
        );
        assert!(
            snapshot.osc7_cwd_authoritative,
            "snapshot must carry osc7_cwd_authoritative past the freshness window"
        );

        let changed = apply_probe_result(
            &mut state,
            ProbeResult {
                session_id,
                liveness: Some(SessionProcessLiveness {
                    foreground_job_active: true,
                }),
                cwd: Some("/Users/local".into()),
                foreground_command: Some("ssh".into()),
            },
        );
        assert!(changed, "liveness and foreground_command updated");
        assert_eq!(
            state.cached_cwds.get(&session_id).map(String::as_str),
            Some("/home/remote/project"),
            "proc_pidinfo local ssh cwd must not overwrite authoritative OSC 7 cwd"
        );
        assert_eq!(
            state
                .cached_foreground_commands
                .get(&session_id)
                .map(String::as_str),
            Some("ssh")
        );
        assert!(state.targets[0].osc7_cwd_authoritative);
        Ok(())
    }

    #[test]
    fn local_cwd_is_restored_once_foreground_command_returns_to_local_shell()
    -> Result<(), CoreError> {
        let session_id = SessionId::new(506);
        let mut state = PtyProbeState::default();
        let mut target = make_test_probe_target(session_id)?;
        target.osc7_cwd_authoritative = true;
        state.targets.push(target);
        state
            .cached_cwds
            .insert(session_id, "/home/remote/project".into());
        state
            .cached_foreground_commands
            .insert(session_id, "ssh".into());

        let changed = apply_probe_result(
            &mut state,
            ProbeResult {
                session_id,
                liveness: Some(SessionProcessLiveness {
                    foreground_job_active: false,
                }),
                cwd: Some("/Users/local".into()),
                foreground_command: Some("zsh".into()),
            },
        );
        assert!(changed);
        assert_eq!(
            state.cached_cwds.get(&session_id).map(String::as_str),
            Some("/Users/local"),
            "local cwd must be restored once ssh exits back to zsh"
        );
        assert_eq!(
            state
                .cached_foreground_commands
                .get(&session_id)
                .map(String::as_str),
            Some("zsh")
        );
        assert!(
            !state.targets[0].osc7_cwd_authoritative,
            "osc7_cwd_authoritative must be cleared once local proc_pidinfo updates cwd"
        );
        Ok(())
    }

    #[test]
    fn poll_events_prioritized_with_secondary_keeps_helper_active_and_unthrottled()
    -> Result<(), CoreError> {
        #[derive(Debug)]
        struct NoopChildKiller;

        impl ChildKiller for NoopChildKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }

            fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
                Box::new(Self)
            }
        }

        let mut backend = LocalPtySessionBackend::new();
        let active_id = SessionId::new(901);
        let helper_id = SessionId::new(902);
        let bg_id = SessionId::new(903);

        let make_session = || -> Result<(SyncSender<SessionOutputEvent>, LiveLocalPtySession), CoreError> {
            let pair = native_pty_system()
                .openpty(PtySize::default())
                .map_err(|err| CoreError::backend("open test pty", err.to_string()))?;
            let (output_tx, output_rx) = mpsc::sync_channel(MAX_QUEUED_CHUNKS_PER_SESSION);
            let (write_tx, _write_rx) = mpsc::sync_channel(4);
            let session = LiveLocalPtySession {
                master: Arc::new(Mutex::new(pair.master)),
                output_rx,
                write_tx,
                killer: Box::new(NoopChildKiller),
                is_active: Arc::new(AtomicBool::new(false)),
            };
            Ok((output_tx, session))
        };

        let (active_tx, active_session) = make_session()?;
        let (helper_tx, helper_session) = make_session()?;
        let (bg_tx, bg_session) = make_session()?;

        let active_flag = Arc::clone(&active_session.is_active);
        let helper_flag = Arc::clone(&helper_session.is_active);
        let bg_flag = Arc::clone(&bg_session.is_active);

        backend.sessions.insert(active_id, active_session);
        backend.sessions.insert(helper_id, helper_session);
        backend.sessions.insert(bg_id, bg_session);

        active_tx
            .send(SessionOutputEvent::Output {
                session_id: active_id,
                bytes: b"active".to_vec(),
            })
            .map_err(|err| CoreError::backend("send active", err.to_string()))?;
        helper_tx
            .send(SessionOutputEvent::Output {
                session_id: helper_id,
                bytes: b"helper".to_vec(),
            })
            .map_err(|err| CoreError::backend("send helper", err.to_string()))?;
        bg_tx
            .send(SessionOutputEvent::Output {
                session_id: bg_id,
                bytes: b"bg".to_vec(),
            })
            .map_err(|err| CoreError::backend("send bg", err.to_string()))?;

        let events = backend.poll_events_prioritized_with_secondary(Some(active_id), Some(helper_id));
        assert!(active_flag.load(Ordering::Relaxed));
        assert!(
            helper_flag.load(Ordering::Relaxed),
            "secondary prioritized helper session must stay on foreground QoS"
        );
        assert!(
            !bg_flag.load(Ordering::Relaxed),
            "non-prioritized background session must remain on background QoS"
        );
        let order: Vec<SessionId> = events
            .iter()
            .filter_map(|event| match event {
                SessionOutputEvent::Output { session_id, .. } => Some(*session_id),
                _ => None,
            })
            .collect();
        assert_eq!(order, vec![active_id, helper_id, bg_id]);

        // Clearing secondary priority demotes helper back to background QoS.
        let _ = backend.poll_events_prioritized_with_secondary(Some(active_id), None);
        assert!(active_flag.load(Ordering::Relaxed));
        assert!(!helper_flag.load(Ordering::Relaxed));
        Ok(())
    }
}
