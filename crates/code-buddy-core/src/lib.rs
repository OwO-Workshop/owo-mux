//! Pure-Rust domain model, state machine, and port traits for Code Buddy.

mod artifacts;
mod controller;
mod domain;
mod error;
mod input;
mod runtime;
mod session_backend;
mod terminal;

pub use artifacts::{
    ArtifactError, ArtifactKind, ArtifactResolver, DEFAULT_ENTRY_FILENAME, DirectoryFingerprint,
    ResolvedArtifact, ResolvedAsset, WebViewBounds, compute_artifact_fingerprint,
    encode_url_path_segments, is_allowed_navigation_url, mime_type_for_path,
};
pub use controller::CockpitController;
pub use domain::{
    Artifact, ArtifactId, ArtifactTarget, Buddy, BuddyId, BuddySpecies, Host, HostId, HostKind,
    KeepAliveState, Panel, PanelId, PanelSlot, Session, SessionId, SessionStatus, Ticket, TicketId,
    TicketState,
};
pub use error::CoreError;
pub use input::{KeyModifiers, TerminalKeyInput, encode_key_input, encode_paste_bytes};
pub use runtime::{CockpitRuntime, TerminalFactory};
#[cfg(any(test, feature = "sim"))]
pub use session_backend::SimSessionBackend;
pub use session_backend::{SessionBackend, SessionOutputEvent, SessionSpawnConfig};
#[cfg(any(test, feature = "sim"))]
pub use terminal::SimTerminalBackend;
pub use terminal::{
    DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, TerminalBackend,
    TerminalCell, TerminalCellStyle, TerminalCursor, TerminalEvent, TerminalPalette, TerminalRgb,
    TerminalRow, TerminalScroll, TerminalSize, TerminalSnapshot,
};
