#[cfg(any(test, feature = "sim"))]
use std::collections::HashMap;

use crate::domain::{HostId, SessionId};
use crate::error::CoreError;
use crate::terminal::TerminalSize;

/// OS-level foreground process liveness snapshot for a running Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionProcessLiveness {
    /// True when a foreground job (other than the idle interactive login shell) owns the PTY.
    pub foreground_job_active: bool,
}

/// Configuration passed to a `SessionBackend` when starting a new Session process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpawnConfig {
    pub session_id: SessionId,
    pub host_id: HostId,
    /// Optional Session title passed to backends that name windows (for example `tmux new-window -n`).
    pub title: Option<String>,
    /// Optional explicit executable path. When `None`, the backend launches the user's login shell.
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<String>,
    pub initial_size: TerminalSize,
}

/// Asynchronous event emitted by a `SessionBackend` back into the cockpit runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutputEvent {
    Output {
        session_id: SessionId,
        bytes: Vec<u8>,
    },
    Exited {
        session_id: SessionId,
        exit_code: Option<i32>,
    },
    Error {
        session_id: SessionId,
        message: String,
    },
}

/// Transport-agnostic Session runtime seam (local native PTYs on `mbp`, `tmux -CC` on `mini`, or sim).
///
/// Dropping a local backend terminates owned local PTYs; remote SSH backends detach on drop so
/// remote `tmux` sessions outlive local app restarts.
pub trait SessionBackend {
    /// Spawns a live Session process according to `config`.
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError>;

    /// Writes raw user or terminal response bytes into the Session's PTY input stream.
    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError>;

    /// Updates the Session PTY dimensions after a viewport resize.
    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError>;

    /// Terminates and cleans up a running Session.
    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError>;

    /// Drains pending output, exit, or error events from active Sessions.
    fn poll_events(&mut self) -> Vec<SessionOutputEvent>;

    /// Drains pending events while prioritizing `active_session` to prevent background head-of-line blocking.
    fn poll_events_prioritized(
        &mut self,
        _active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        self.poll_events()
    }

    /// Records that `session_id` emitted an authoritative OSC 7 working directory update at `now_ms`.
    fn notify_osc7_working_directory(
        &mut self,
        _session_id: SessionId,
        _working_directory: &str,
        _now_ms: u64,
    ) {
    }

    /// Returns `true` when background probes refreshed cached liveness or cwd metadata since the last poll.
    fn take_metadata_dirty(&mut self) -> bool {
        false
    }

    /// Inspects OS-level foreground process liveness (`tcgetpgrp` / remote `tmux`) when supported.
    fn session_liveness(&self, _session_id: SessionId) -> Option<SessionProcessLiveness> {
        None
    }

    /// Inspects the OS-level or transport-reported working directory (`proc_pidinfo` / remote `tmux`) when supported.
    fn session_working_directory(&self, _session_id: SessionId) -> Option<String> {
        None
    }

    /// Inspects the OS-level or transport-reported foreground command (`proc_name(tcgetpgrp)` / `tmux #{pane_current_command}`) when supported.
    fn session_foreground_command(&self, _session_id: SessionId) -> Option<String> {
        None
    }

    /// Inspects the transport-reported terminal pane title (`tmux #{pane_title}`) when supported.
    fn session_pane_title(&self, _session_id: SessionId) -> Option<String> {
        None
    }
}

/// Per-Session simulated state stored inside `SimSessionBackend`.
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
struct SimSessionRecord {
    /// Original spawn configuration recorded for test assertions.
    spawn_config: SessionSpawnConfig,
    /// Concatenated raw bytes written via `write_input` for test assertions.
    written_input: Vec<u8>,
    /// Latest `TerminalSize` applied via spawn or `resize_session`.
    current_size: TerminalSize,
    /// Injected Layer 2 foreground job liveness returned by `session_liveness`.
    liveness: Option<SessionProcessLiveness>,
    /// Injected OS/transport working directory returned by `session_working_directory`.
    working_directory: Option<String>,
    /// Injected foreground command name returned by `session_foreground_command`.
    foreground_command: Option<String>,
    /// Injected transport pane title returned by `session_pane_title`.
    pane_title: Option<String>,
}

/// In-memory `SessionBackend` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Default)]
pub struct SimSessionBackend {
    /// Active simulated Sessions keyed by `SessionId`.
    sessions: HashMap<SessionId, SimSessionRecord>,
    /// Queued output/exit/error events drained on the next `poll_events` call.
    queued_events: Vec<SessionOutputEvent>,
    /// One-shot error message injected into the next `spawn_session` call.
    fail_next_spawn: Option<String>,
    /// One-shot `(session_id, message)` error injected into the next matching `write_input` call.
    fail_next_write: Option<(SessionId, String)>,
}

#[cfg(any(test, feature = "sim"))]
impl SimSessionBackend {
    /// Creates an empty simulated Session backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// Injects a failure on the next `spawn_session` call for rollback testing.
    pub fn fail_next_spawn(&mut self, message: impl Into<String>) {
        self.fail_next_spawn = Some(message.into());
    }

    /// Injects a failure on the next `write_input` call to `session_id` for fault-isolation tests.
    pub fn fail_next_write(&mut self, session_id: SessionId, message: impl Into<String>) {
        self.fail_next_write = Some((session_id, message.into()));
    }

    /// Returns all bytes written to a simulated Session so tests can assert exact input.
    pub fn written_input(&self, session_id: SessionId) -> Option<&[u8]> {
        self.sessions
            .get(&session_id)
            .map(|record| record.written_input.as_slice())
    }

    /// Returns the last recorded terminal size for a simulated Session.
    pub fn recorded_size(&self, session_id: SessionId) -> Option<TerminalSize> {
        self.sessions
            .get(&session_id)
            .map(|record| record.current_size)
    }

    /// Returns the recorded spawn title for a simulated Session, if any.
    pub fn recorded_title(&self, session_id: SessionId) -> Option<&str> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.spawn_config.title.as_deref())
    }

    /// Returns the full `SessionSpawnConfig` recorded when `session_id` was spawned.
    pub fn spawn_config(&self, session_id: SessionId) -> Option<&SessionSpawnConfig> {
        self.sessions
            .get(&session_id)
            .map(|record| &record.spawn_config)
    }

    /// Sets simulated foreground process liveness for a Session so tests can exercise Layer 2.
    pub fn set_liveness(
        &mut self,
        session_id: SessionId,
        liveness: Option<SessionProcessLiveness>,
    ) -> Result<(), CoreError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.liveness = liveness;
        Ok(())
    }

    /// Sets simulated OS/transport working directory for a Session so tests can exercise cwd polling.
    pub fn set_working_directory(
        &mut self,
        session_id: SessionId,
        working_directory: Option<String>,
    ) -> Result<(), CoreError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.working_directory = working_directory;
        Ok(())
    }

    /// Sets simulated foreground command name (`proc_name` / `#{pane_current_command}`) for agent detection tests.
    pub fn set_foreground_command(
        &mut self,
        session_id: SessionId,
        foreground_command: Option<String>,
    ) -> Result<(), CoreError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.foreground_command = foreground_command;
        Ok(())
    }

    /// Sets simulated transport pane title (`#{pane_title}`) for agent detection tests.
    pub fn set_pane_title(
        &mut self,
        session_id: SessionId,
        pane_title: Option<String>,
    ) -> Result<(), CoreError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.pane_title = pane_title;
        Ok(())
    }

    /// Enqueues simulated output bytes as though emitted by the Session PTY.
    pub fn push_output(&mut self, session_id: SessionId, bytes: Vec<u8>) -> Result<(), CoreError> {
        self.require_session(session_id)?;
        self.queued_events
            .push(SessionOutputEvent::Output { session_id, bytes });
        Ok(())
    }

    /// Enqueues a simulated process exit event.
    pub fn push_exit(
        &mut self,
        session_id: SessionId,
        exit_code: Option<i32>,
    ) -> Result<(), CoreError> {
        self.require_session(session_id)?;
        self.queued_events.push(SessionOutputEvent::Exited {
            session_id,
            exit_code,
        });
        Ok(())
    }

    /// Enqueues a simulated backend error event.
    pub fn push_error(
        &mut self,
        session_id: SessionId,
        message: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.require_session(session_id)?;
        self.queued_events.push(SessionOutputEvent::Error {
            session_id,
            message: message.into(),
        });
        Ok(())
    }

    /// Verifies that `session_id` exists in `self.sessions`, returning `CoreError::UnknownSession` otherwise.
    fn require_session(&self, session_id: SessionId) -> Result<(), CoreError> {
        if !self.sessions.contains_key(&session_id) {
            return Err(CoreError::UnknownSession(session_id));
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "sim"))]
impl SessionBackend for SimSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        if let Some(message) = self.fail_next_spawn.take() {
            return Err(CoreError::backend("sim spawn", message));
        }
        if self.sessions.contains_key(&config.session_id) {
            return Err(CoreError::DuplicateSession(config.session_id));
        }
        let session_id = config.session_id;
        let current_size = config.initial_size;
        self.sessions.insert(
            session_id,
            SimSessionRecord {
                spawn_config: config,
                written_input: Vec::new(),
                current_size,
                liveness: None,
                working_directory: None,
                foreground_command: None,
                pane_title: None,
            },
        );
        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        if let Some((target_id, message)) = self.fail_next_write.take() {
            if target_id == session_id {
                return Err(CoreError::backend("sim write", message));
            }
            self.fail_next_write = Some((target_id, message));
        }
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.written_input.extend_from_slice(bytes);
        Ok(())
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        record.current_size = size;
        Ok(())
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.sessions
            .remove(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        std::mem::take(&mut self.queued_events)
    }

    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.liveness)
    }

    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.working_directory.clone())
    }

    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.foreground_command.clone())
    }

    fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.pane_title.clone())
    }
}
