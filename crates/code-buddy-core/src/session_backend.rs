use std::collections::HashMap;

use crate::domain::{HostId, SessionId};
use crate::error::CoreError;
use crate::terminal::TerminalSize;

/// Configuration passed to a `SessionBackend` when starting a new Session process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpawnConfig {
    pub session_id: SessionId,
    pub host_id: HostId,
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

    /// Drains any pending output, exit, or error events from active Sessions.
    fn poll_events(&mut self) -> Vec<SessionOutputEvent>;
}

#[derive(Debug, Clone)]
struct SimSessionRecord {
    written_input: Vec<u8>,
    current_size: TerminalSize,
}

/// In-memory `SessionBackend` sim shipped alongside the seam (PROG-039).
#[derive(Debug, Default)]
pub struct SimSessionBackend {
    sessions: HashMap<SessionId, SimSessionRecord>,
    queued_events: Vec<SessionOutputEvent>,
}

impl SimSessionBackend {
    /// Creates an empty simulated Session backend.
    pub fn new() -> Self {
        Self::default()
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

    /// Enqueues simulated output bytes as though emitted by the Session PTY.
    pub fn push_output(&mut self, session_id: SessionId, bytes: Vec<u8>) -> Result<(), CoreError> {
        if !self.sessions.contains_key(&session_id) {
            return Err(CoreError::UnknownSession(session_id));
        }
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
        if !self.sessions.contains_key(&session_id) {
            return Err(CoreError::UnknownSession(session_id));
        }
        self.queued_events.push(SessionOutputEvent::Exited {
            session_id,
            exit_code,
        });
        Ok(())
    }
}

impl SessionBackend for SimSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        self.sessions.insert(
            config.session_id,
            SimSessionRecord {
                written_input: Vec::new(),
                current_size: config.initial_size,
            },
        );
        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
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
}
