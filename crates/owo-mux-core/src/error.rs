use std::fmt;

use crate::domain::{HostId, PanelSlot, SessionId, TicketId};

/// Typed domain errors returned across `owo-mux-core` seams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// Referenced a Host that has not been registered with the controller.
    UnknownHost(HostId),
    /// Referenced a Session that does not exist in the controller or backend.
    UnknownSession(SessionId),
    /// Attempted to spawn a Session with an identifier already active in the backend.
    DuplicateSession(SessionId),
    /// Referenced a Panel slot that has not been registered.
    UnknownPanel(PanelSlot),
    /// Requested a 1-based Session shortcut index outside the current Session list.
    SessionIndexOutOfRange { index: usize, count: usize },
    /// Attempted to create or rename a Session with an empty or whitespace-only title.
    EmptySessionTitle,
    /// Referenced a Sidebar Session folder identifier that does not exist in the controller.
    UnknownFolder(String),
    /// Attempted to create or rename a Sidebar Session folder with an empty or whitespace-only name.
    EmptyFolderName,
    /// Attempted to group a Session with itself into a new folder.
    CannotGroupSameSession(SessionId),
    /// Terminal dimensions must be strictly positive in both columns and rows.
    InvalidTerminalSize { cols: u16, rows: u16 },
    /// A port adapter failed while talking to its underlying engine or OS primitive.
    BackendFailure { context: String, message: String },
    /// Referenced a Ticket that is unknown or not linked to an active Session.
    UnknownTicket(TicketId),
    /// Supplied repository slug did not match validated `owner/repo` syntax.
    InvalidRepoSlug(String),
    /// Configuration file (`~/.config/owo/mux.toml`) failed validation.
    InvalidConfig { key: String, message: String },
    /// Worktree Dispatch request failed precondition validation before running effects.
    InvalidDispatchRequest { field: String, message: String },
    /// A monotonically increasing identifier counter overflowed.
    ArithmeticOverflow,
}

impl CoreError {
    /// Wraps a backend error with the operation context that failed.
    pub fn backend(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BackendFailure {
            context: context.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownHost(host_id) => write!(f, "unknown host: {host_id}"),
            Self::UnknownSession(session_id) => write!(f, "unknown session: {session_id}"),
            Self::DuplicateSession(session_id) => {
                write!(f, "session already active in backend: {session_id}")
            }
            Self::UnknownPanel(slot) => write!(f, "unknown panel slot: {slot:?}"),
            Self::SessionIndexOutOfRange { index, count } => {
                write!(f, "session index {index} out of range for {count} sessions")
            }
            Self::EmptySessionTitle => write!(f, "session title cannot be empty"),
            Self::UnknownFolder(folder_id) => write!(f, "unknown session folder: {folder_id}"),
            Self::EmptyFolderName => write!(f, "folder name cannot be empty"),
            Self::CannotGroupSameSession(session_id) => {
                write!(f, "cannot group session {session_id} with itself")
            }
            Self::InvalidTerminalSize { cols, rows } => {
                write!(
                    f,
                    "terminal size {cols}x{rows} must have positive cols and rows"
                )
            }
            Self::BackendFailure { context, message } => {
                write!(f, "{context}: {message}")
            }
            Self::UnknownTicket(ticket_id) => write!(f, "unknown or unlinked ticket: {ticket_id}"),
            Self::InvalidRepoSlug(raw) => {
                write!(f, "invalid repository slug `{raw}` (expected owner/repo)")
            }
            Self::InvalidConfig { key, message } => write!(f, "invalid config `{key}`: {message}"),
            Self::InvalidDispatchRequest { field, message } => {
                write!(f, "invalid dispatch request `{field}`: {message}")
            }
            Self::ArithmeticOverflow => write!(f, "identifier counter overflow"),
        }
    }
}

impl std::error::Error for CoreError {}
