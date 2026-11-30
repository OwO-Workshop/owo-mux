//! Pure-Rust domain model, state machine, and port traits for Code Buddy.

mod controller;
mod domain;
mod error;
mod input;
mod runtime;
mod session_backend;
mod terminal;
mod tickets;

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
#[cfg(any(test, feature = "sim"))]
pub use tickets::SimTicketSource;
pub use tickets::{
    CONFIG_RELATIVE_PATH, DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST, DispatchPlan,
    DispatchRequest, FALLBACK_BRANCH_SLUG, GroupedTicket, GroupedTickets, MAX_BRANCH_SLUG_LEN,
    READY_FOR_AGENT_LABEL, RepoSlug, TicketFilter, TicketFuture, TicketRecord, TicketSource,
    TicketsConfig, WORKTREE_SETUP_HOOK_RELATIVE_PATH, build_agent_invocation, default_config_path,
    extract_fallback_blockers, extract_fallback_parent, group_tickets, merge_watched_repos,
    parse_github_remote_url, parse_tickets_config, plan_worktree_dispatch, slugify_issue_title,
};
