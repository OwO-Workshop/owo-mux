use std::collections::HashMap;

use crate::controller::CockpitController;
use crate::domain::{Host, HostId, PanelSlot, SessionId, SessionStatus};
use crate::error::CoreError;
use crate::input::{TerminalKeyInput, encode_key_input, encode_paste_bytes};
use crate::session_backend::{SessionBackend, SessionOutputEvent, SessionSpawnConfig};
use crate::terminal::{
    TerminalBackend, TerminalEvent, TerminalScroll, TerminalSize, TerminalSnapshot,
};

/// Factory function creating a `TerminalBackend` sized to the current viewport.
pub type TerminalFactory<T> = fn(TerminalSize) -> Result<T, CoreError>;

/// Orchestrates `CockpitController`, `SessionBackend`, and per-Session `TerminalBackend` instances.
///
/// Keeping this orchestration pure and generic over both seams lets TDD suites verify the full
/// lifecycle in memory while the GPUI desktop shell remains a thin presentation layer.
pub struct CockpitRuntime<S, T>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    local_host_id: HostId,
    controller: CockpitController,
    session_backend: S,
    terminals: HashMap<SessionId, T>,
    terminal_factory: TerminalFactory<T>,
    viewport_size: TerminalSize,
}

impl<S, T> CockpitRuntime<S, T>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    /// Creates a new cockpit runtime bound to `local_host`, `session_backend`, and `terminal_factory`.
    pub fn new(
        local_host: Host,
        session_backend: S,
        viewport_size: TerminalSize,
        terminal_factory: TerminalFactory<T>,
    ) -> Self {
        let local_host_id = local_host.id.clone();
        Self {
            local_host_id,
            controller: CockpitController::new(local_host),
            session_backend,
            terminals: HashMap::new(),
            terminal_factory,
            viewport_size,
        }
    }

    /// Returns a read-only view of the underlying `CockpitController`.
    pub fn controller(&self) -> &CockpitController {
        &self.controller
    }

    /// Returns a read-only reference to the `SessionBackend`.
    pub fn session_backend(&self) -> &S {
        &self.session_backend
    }

    /// Returns a mutable reference to the `SessionBackend`.
    pub fn session_backend_mut(&mut self) -> &mut S {
        &mut self.session_backend
    }

    /// Returns the current terminal viewport dimensions shared by active Sessions.
    pub const fn viewport_size(&self) -> TerminalSize {
        self.viewport_size
    }

    /// Registers an additional Host (for example a remote SSH Host loaded from `config.toml`).
    pub fn register_host(&mut self, host: Host) -> Result<(), CoreError> {
        self.controller.register_host(host)
    }

    /// Adopts an already-running remote Session without spawning a new process or stealing active focus.
    pub fn adopt_session(
        &mut self,
        host_id: &HostId,
        title: String,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        let previous_active = self.controller.active_session_id();
        let session_id = self
            .controller
            .create_session(host_id, title, working_directory)?;

        let terminal = match (self.terminal_factory)(self.viewport_size) {
            Ok(terminal) => terminal,
            Err(err) => {
                self.controller
                    .rollback_created_session(session_id, previous_active);
                return Err(err);
            }
        };

        if let Some(prev_id) = previous_active {
            let _ = self.controller.focus_session(prev_id);
        }
        self.terminals.insert(session_id, terminal);
        Ok(session_id)
    }

    /// Spawns a Session on `host_id` with an optional explicit executable and arguments.
    pub fn spawn_session(
        &mut self,
        host_id: &HostId,
        title: String,
        program: Option<String>,
        args: Vec<String>,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        let previous_active = self.controller.active_session_id();
        let session_id =
            self.controller
                .create_session(host_id, title, working_directory.clone())?;

        let terminal = match (self.terminal_factory)(self.viewport_size) {
            Ok(terminal) => terminal,
            Err(err) => {
                self.controller
                    .rollback_created_session(session_id, previous_active);
                return Err(err);
            }
        };

        let spawn_result = self.session_backend.spawn_session(SessionSpawnConfig {
            session_id,
            host_id: host_id.clone(),
            program,
            args,
            working_directory,
            initial_size: self.viewport_size,
        });

        if let Err(err) = spawn_result {
            self.controller
                .rollback_created_session(session_id, previous_active);
            return Err(err);
        }

        self.terminals.insert(session_id, terminal);
        Ok(session_id)
    }

    /// Spawns a local interactive login-shell Session on the local Host and focuses it.
    pub fn spawn_local_session(
        &mut self,
        title: String,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        let host_id = self.local_host_id.clone();
        self.spawn_session(&host_id, title, None, Vec::new(), working_directory)
    }

    /// Closes a Session cleanly across controller, PTY backend, and terminal engine.
    pub fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.controller.close_session(session_id)?;
        self.terminals.remove(&session_id);
        match self.session_backend.close_session(session_id) {
            Ok(()) | Err(CoreError::UnknownSession(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Focuses the given Session.
    pub fn focus_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.controller.focus_session(session_id)
    }

    /// Focuses a Session by 1-based shortcut number (`Cmd+1..9`).
    pub fn focus_session_by_number(
        &mut self,
        one_based_index: usize,
    ) -> Result<SessionId, CoreError> {
        self.controller.focus_session_by_number(one_based_index)
    }

    /// Advances focus to the next Session (`Cmd+Option+Down`).
    pub fn focus_next_session(&mut self) -> Option<SessionId> {
        self.controller.focus_next_session()
    }

    /// Moves focus to the previous Session (`Cmd+Option+Up`).
    pub fn focus_previous_session(&mut self) -> Option<SessionId> {
        self.controller.focus_previous_session()
    }

    /// Cycles focus to the next Session needing attention (`Cmd+Shift+U`).
    pub fn focus_next_attention_session(&mut self) -> Option<SessionId> {
        self.controller.focus_next_attention_session()
    }

    /// Toggles visibility of a modular Panel slot.
    pub fn toggle_panel(&mut self, slot: PanelSlot) -> Result<bool, CoreError> {
        self.controller.toggle_panel(slot)
    }

    /// Encodes a keyboard press for the active Session and writes the VT bytes to its PTY.
    pub fn send_key_to_active(&mut self, input: &TerminalKeyInput) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let app_cursor = match self.terminals.get(&active_id) {
            Some(terminal) => terminal.application_cursor_keys_enabled()?,
            None => false,
        };
        let Some(bytes) = encode_key_input(input, app_cursor) else {
            return Ok(false);
        };
        self.write_user_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Encodes clipboard text for the active Session (respecting bracketed paste) and writes it to its PTY.
    pub fn send_paste_to_active(&mut self, text: &str) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let bracketed = match self.terminals.get(&active_id) {
            Some(terminal) => terminal.bracketed_paste_enabled()?,
            None => false,
        };
        let bytes = encode_paste_bytes(text, bracketed);
        self.write_user_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Scrolls the active Session's terminal viewport.
    pub fn scroll_active_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        if let Some(terminal) = self.active_terminal_mut() {
            terminal.scroll_viewport(scroll)?;
        }
        Ok(())
    }

    /// Updates viewport dimensions across every active terminal engine and live PTY backend.
    pub fn resize_viewport(&mut self, new_size: TerminalSize) -> Result<(), CoreError> {
        if self.viewport_size == new_size {
            return Ok(());
        }

        let sessions: Vec<(SessionId, SessionStatus)> = self
            .controller
            .sessions()
            .iter()
            .map(|session| (session.id, session.status))
            .collect();

        let mut first_error: Option<CoreError> = None;
        for (session_id, status) in sessions {
            if let Some(terminal) = self.terminals.get_mut(&session_id)
                && let Err(err) = terminal.resize(new_size)
                && first_error.is_none()
            {
                first_error = Some(err);
            }
            if matches!(
                status,
                SessionStatus::Running | SessionStatus::NeedsAttention
            ) && let Err(err) = self.session_backend.resize_session(session_id, new_size)
                && !matches!(err, CoreError::UnknownSession(_))
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => {
                self.viewport_size = new_size;
                Ok(())
            }
        }
    }

    /// Drains pending Session output/exit/error events into terminal engines and controller state.
    ///
    /// Processes the entire polled batch so a failure on one Session never drops events for others.
    /// Returns `Ok(true)` when at least one event updated state, or `Err` with the first error encountered.
    pub fn pump_events(&mut self) -> Result<bool, CoreError> {
        let events = self.session_backend.poll_events();
        if events.is_empty() {
            return Ok(false);
        }

        let mut first_error: Option<CoreError> = None;

        for event in events {
            let step_result = match event {
                SessionOutputEvent::Output { session_id, bytes } => {
                    self.apply_session_output(session_id, &bytes)
                }
                SessionOutputEvent::Exited {
                    session_id,
                    exit_code,
                } => {
                    let status = match exit_code {
                        Some(0) | None => SessionStatus::Stopped,
                        Some(_) => SessionStatus::Error,
                    };
                    ignore_unknown_session(self.controller.set_session_status(session_id, status))
                }
                SessionOutputEvent::Error {
                    session_id,
                    message,
                } => {
                    let _ = ignore_unknown_session(
                        self.controller
                            .set_session_status(session_id, SessionStatus::Error),
                    );
                    Err(CoreError::backend(format!("session {session_id}"), message))
                }
            };

            if let Err(err) = step_result
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(true),
        }
    }

    /// Captures a renderable snapshot for the currently focused Session, if any.
    pub fn active_snapshot(&mut self) -> Result<Option<TerminalSnapshot>, CoreError> {
        match self.active_terminal_mut() {
            Some(terminal) => terminal.snapshot().map(Some),
            None => Ok(None),
        }
    }

    /// Extracts trimmed visible text from the active Session's terminal viewport (for clipboard copy).
    pub fn active_visible_text(&mut self) -> Result<Option<String>, CoreError> {
        match self.active_terminal_mut() {
            Some(terminal) => terminal.visible_text().map(Some),
            None => Ok(None),
        }
    }

    fn active_terminal_mut(&mut self) -> Option<&mut T> {
        let active_id = self.controller.active_session_id()?;
        self.terminals.get_mut(&active_id)
    }

    fn write_user_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        self.session_backend.write_input(session_id, bytes)?;
        // Typing into a Session snaps scrollback back to the live prompt and clears NeedsAttention.
        if let Some(terminal) = self.terminals.get_mut(&session_id) {
            terminal.scroll_viewport(TerminalScroll::Bottom)?;
        }
        if self
            .controller
            .session(session_id)
            .is_some_and(|session| session.status == SessionStatus::NeedsAttention)
        {
            self.controller
                .set_session_status(session_id, SessionStatus::Running)?;
        }
        Ok(())
    }

    fn apply_session_output(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        let Some(terminal) = self.terminals.get_mut(&session_id) else {
            // In-flight bytes for a Session that was already closed can safely be dropped.
            return Ok(());
        };
        terminal.feed_bytes(bytes)?;
        let terminal_events = terminal.drain_events();
        let mut first_error: Option<CoreError> = None;

        for term_event in terminal_events {
            let result = match term_event {
                TerminalEvent::TitleChanged(title) => {
                    if title.trim().is_empty() {
                        Ok(())
                    } else {
                        ignore_unknown_session(self.controller.set_session_title(session_id, title))
                    }
                }
                TerminalEvent::Bell => {
                    // Only flag background Sessions on raw BEL so hitting Backspace in an active zsh prompt
                    // does not stick the current Session in NeedsAttention.
                    if self.controller.active_session_id() != Some(session_id) {
                        ignore_unknown_session(
                            self.controller
                                .set_session_status(session_id, SessionStatus::NeedsAttention),
                        )
                    } else {
                        Ok(())
                    }
                }
                TerminalEvent::PtyWrite(reply_bytes) => ignore_unknown_session(
                    self.session_backend.write_input(session_id, &reply_bytes),
                ),
                TerminalEvent::WorkingDirectoryChanged(pwd) => ignore_unknown_session(
                    self.controller
                        .set_session_working_directory(session_id, pwd),
                ),
                TerminalEvent::DesktopNotification { .. }
                | TerminalEvent::ProgressReport { .. } => Ok(()),
            };
            if let Err(err) = result
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// Ignores `CoreError::UnknownSession` for late in-flight events belonging to an already-closed Session.
fn ignore_unknown_session(result: Result<(), CoreError>) -> Result<(), CoreError> {
    match result {
        Ok(()) | Err(CoreError::UnknownSession(_)) => Ok(()),
        Err(err) => Err(err),
    }
}
