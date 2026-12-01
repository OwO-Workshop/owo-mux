//! Pure-Rust domain model, state machine, and port traits for Code Buddy.

mod controller;
mod domain;
mod error;
mod host_config;
mod input;
mod runtime;
mod session_backend;
mod terminal;
mod tmux_control;

pub use controller::CockpitController;
pub use domain::{
    Artifact, ArtifactId, ArtifactTarget, Buddy, BuddyId, BuddySpecies, Host, HostId, HostKind,
    KeepAliveState, Panel, PanelId, PanelSlot, Session, SessionId, SessionStatus, Ticket, TicketId,
    TicketState,
};
pub use error::CoreError;
pub use host_config::{
    CodeBuddyConfig, DEFAULT_CONTROL_PERSIST_SECS, DEFAULT_SERVER_ALIVE_COUNT_MAX,
    DEFAULT_SERVER_ALIVE_INTERVAL_SECS, DEFAULT_SSH_CONNECT_TIMEOUT_SECS,
    DEFAULT_TMUX_SESSION_NAME, HostConfigError, MAX_CONTROL_PATH_BYTES, RemoteHostConfig,
    build_remote_tmux_command, build_ssh_control_args, default_control_socket_path,
};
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
pub use tmux_control::{
    DEFAULT_PAUSE_AFTER_SECS, TmuxCommandBlock, TmuxControlEvent, TmuxControlParser,
    TmuxFlowController, TmuxLayoutChange, TmuxPaneInfo, TmuxPassthroughUnwrapper,
    TmuxPauseRecovery, TmuxProtocolError, decode_tmux_octal_bytes, encode_capture_pane,
    encode_continue_pane, encode_detach_client, encode_kill_pane, encode_list_panes,
    encode_new_window, encode_refresh_client_pause_after, encode_refresh_client_size,
    encode_send_keys_hex, encode_set_remain_on_exit, parse_pane_list, parse_pane_row,
    unwrap_tmux_passthrough_sequences, validate_pane_id, validate_window_id,
};
