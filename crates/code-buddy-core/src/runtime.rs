use std::collections::HashMap;

use crate::controller::CockpitController;
use crate::domain::{Host, HostId, SessionId, SessionStatus};
use crate::error::CoreError;
use crate::input::{TerminalKeyInput, encode_key_input, encode_paste_bytes};
use crate::session_backend::{SessionBackend, SessionOutputEvent, SessionSpawnConfig};
use crate::terminal::{
    TerminalBackend, TerminalEvent, TerminalScroll, TerminalSize, TerminalSnapshot,
};

/// Orchestrates `CockpitController`, `SessionBackend`, and per-Session `TerminalBackend` instances.
///
/// Keeping this orchestration pure and generic over both seams lets TDD suites verify the full
/// lifecycle in memory while the GPUI desktop shell remains a thin presentation layer.
pub struct CockpitRuntime<S, T, F>
where
    S: SessionBackend,
    T: TerminalBackend,
    F: Fn(TerminalSize) -> Result<T, CoreError>,
{
    local_host_id: HostId,
    controller: CockpitController,
    session_backend: S,
    terminals: HashMap<SessionId, T>,
    terminal_factory: F,
    viewport_size: TerminalSize,
}

impl<S, T, F> CockpitRuntime<S, T, F>
where
    S: SessionBackend,
    T: TerminalBackend,
    F: Fn(TerminalSize) -> Result<T, CoreError>,
{
    /// Creates a new cockpit runtime bound to `local_host`, `session_backend`, and `terminal_factory`.
    pub fn new(
        local_host: Host,
        session_backend: S,
        viewport_size: TerminalSize,
        terminal_factory: F,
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

    /// Returns a mutable reference to the underlying `CockpitController`.
    pub fn controller_mut(&mut self) -> &mut CockpitController {
        &mut self.controller
    }

    /// Returns a read-only reference to the `SessionBackend`.
    pub fn session_backend(&self) -> &S {
        &self.session_backend
    }

    /// Returns a mutable reference to the `SessionBackend`.
    pub fn session_backend_mut(&mut self) -> &mut S {
        &mut self.session_backend
    }

    /// Returns the current terminal viewport geometry.
    pub fn viewport_size(&self) -> TerminalSize {
        self.viewport_size
    }

    /// Spawns a local interactive login-shell Session, creates its terminal engine, and focuses it.
    pub fn spawn_local_session(
        &mut self,
        title: String,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        let terminal = (self.terminal_factory)(self.viewport_size)?;
        let session_id = self.controller.create_session(
            &self.local_host_id.clone(),
            title,
            working_directory.clone(),
        )?;

        let spawn_result = self.session_backend.spawn_session(SessionSpawnConfig {
            session_id,
            host_id: self.local_host_id.clone(),
            program: None,
            args: Vec::new(),
            working_directory,
            initial_size: self.viewport_size,
        });

        if let Err(err) = spawn_result {
            let _ = self.controller.close_session(session_id);
            return Err(err);
        }

        self.terminals.insert(session_id, terminal);
        Ok(session_id)
    }

    /// Closes a Session cleanly across controller, PTY backend, and terminal engine.
    pub fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.controller.close_session(session_id)?;
        self.terminals.remove(&session_id);
        let _ = self.session_backend.close_session(session_id);
        Ok(())
    }

    /// Encodes a keyboard press for the active Session and writes the VT bytes to its PTY.
    pub fn send_key_to_active(&mut self, input: &TerminalKeyInput) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let app_cursor = self
            .terminals
            .get(&active_id)
            .is_some_and(TerminalBackend::application_cursor_keys_enabled);
        let Some(bytes) = encode_key_input(input, app_cursor) else {
            return Ok(false);
        };
        self.session_backend.write_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Encodes clipboard text for the active Session (respecting bracketed paste) and writes it to its PTY.
    pub fn send_paste_to_active(&mut self, text: &str) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let bracketed = self
            .terminals
            .get(&active_id)
            .is_some_and(TerminalBackend::bracketed_paste_enabled);
        let bytes = encode_paste_bytes(text, bracketed);
        self.session_backend.write_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Scrolls the active Session's terminal viewport.
    pub fn scroll_active_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        if let Some(active_id) = self.controller.active_session_id()
            && let Some(terminal) = self.terminals.get_mut(&active_id)
        {
            terminal.scroll_viewport(scroll)?;
        }
        Ok(())
    }

    /// Updates viewport dimensions across every active terminal engine and PTY backend.
    pub fn resize_viewport(&mut self, new_size: TerminalSize) -> Result<(), CoreError> {
        if self.viewport_size == new_size {
            return Ok(());
        }
        self.viewport_size = new_size;
        let session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect();
        for session_id in session_ids {
            if let Some(terminal) = self.terminals.get_mut(&session_id) {
                terminal.resize(new_size)?;
            }
            let _ = self.session_backend.resize_session(session_id, new_size);
        }
        Ok(())
    }

    /// Drains all pending Session output/exit events into terminal engines and controller state.
    ///
    /// Returns `true` when at least one event updated terminal or controller state.
    pub fn pump_events(&mut self) -> Result<bool, CoreError> {
        let events = self.session_backend.poll_events();
        if events.is_empty() {
            return Ok(false);
        }

        for event in events {
            match event {
                SessionOutputEvent::Output { session_id, bytes } => {
                    if let Some(terminal) = self.terminals.get_mut(&session_id) {
                        terminal.feed_bytes(&bytes)?;
                        let terminal_events = terminal.drain_events();
                        for term_event in terminal_events {
                            match term_event {
                                TerminalEvent::TitleChanged(title) => {
                                    if !title.trim().is_empty() {
                                        let _ =
                                            self.controller.set_session_title(session_id, title);
                                    }
                                }
                                TerminalEvent::Bell => {
                                    let _ = self.controller.set_session_status(
                                        session_id,
                                        SessionStatus::NeedsAttention,
                                    );
                                }
                                TerminalEvent::PtyWrite(reply_bytes) => {
                                    let _ =
                                        self.session_backend.write_input(session_id, &reply_bytes);
                                }
                                TerminalEvent::WorkingDirectoryChanged(_) => {}
                            }
                        }
                    }
                }
                SessionOutputEvent::Exited {
                    session_id,
                    exit_code,
                } => {
                    let status = match exit_code {
                        Some(0) | None => SessionStatus::Stopped,
                        Some(_) => SessionStatus::Error,
                    };
                    let _ = self.controller.set_session_status(session_id, status);
                }
                SessionOutputEvent::Error { session_id, .. } => {
                    let _ = self
                        .controller
                        .set_session_status(session_id, SessionStatus::Error);
                }
            }
        }

        Ok(true)
    }

    /// Captures a renderable snapshot for the currently focused Session, if any.
    pub fn active_snapshot(&mut self) -> Result<Option<TerminalSnapshot>, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(None);
        };
        let Some(terminal) = self.terminals.get_mut(&active_id) else {
            return Ok(None);
        };
        terminal.snapshot().map(Some)
    }

    /// Extracts trimmed visible text from the active Session's terminal viewport (for clipboard copy).
    pub fn active_visible_text(&mut self) -> Result<Option<String>, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(None);
        };
        let Some(terminal) = self.terminals.get_mut(&active_id) else {
            return Ok(None);
        };
        terminal.visible_text().map(Some)
    }
}
