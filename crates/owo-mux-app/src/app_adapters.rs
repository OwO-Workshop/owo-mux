//! Zero-cost compile-time adapter enums separating live macOS/PTY/IOKit/AppKit adapters
//! from in-memory simulation doubles (`PROG-045`).
//!
//! In default and release builds (`not(any(test, feature = "sim-harness"))`), each enum contains
//! strictly its single `Live(...)` variant so Rust optimizes away the discriminant and omits
//! 100% of `owo-mux-core/sim` code from the shipped `owo-mux` binary.

#[cfg(any(test, feature = "sim-harness"))]
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;

use owo_mux_core::{
    BellPlayer, CoreError, EchoLatencySummary, HostId, PowerAssertion, PowerAssertionHandle,
    PowerEnvironment, SessionBackend, SessionId, SessionMetadataSnapshot, SessionOutputEvent,
    SessionProcessLiveness, SessionSpawnConfig, TerminalBackend, TerminalEvent, TerminalKeyEvent,
    TerminalMouseEvent, TerminalMouseSurface, TerminalScroll, TerminalScrollbackPoint,
    TerminalSize, TerminalSnapshot, TerminalVtConfig, ToastKind,
};
#[cfg(any(test, feature = "sim-harness"))]
use owo_mux_core::{SimBellPlayer, SimPowerAssertion, SimSessionBackend, SimTerminalBackend};

use crate::control_socket::PtySessionPidProvider;
use crate::ghostty_backend::GhosttyTerminalBackend;
use crate::macos_power::MacOsPowerAssertion;
use crate::panels::MacOsBellPlayer;
use crate::remote_tmux::{
    DiscoveredRemotePane, MultiHostSessionBackend, RemoteConnectionStatus, RemoteTmuxSessionBackend,
};

/// Compile-time `SessionBackend` adapter seam wrapping `MultiHostSessionBackend` and (under
/// `test` / `feature = "sim-harness"`) `SimSessionBackend` (`PROG-045`).
pub enum AppSessionBackend {
    /// Live local PTY / `tmux` and remote SSH `tmux -CC` multi-host session backend.
    Live(Box<MultiHostSessionBackend>),
    /// In-memory deterministic session backend compiled strictly for tests and `sim-harness`.
    #[cfg(any(test, feature = "sim-harness"))]
    Sim {
        /// Core in-memory `SessionBackend` double recording input and serving injected output.
        backend: Box<SimSessionBackend>,
        /// Synthetic per-Host connection status map surfaced to Settings, System Monitor, and `get_state`.
        remote_statuses: BTreeMap<HostId, RemoteConnectionStatus>,
    },
}

impl AppSessionBackend {
    /// Wraps a live `MultiHostSessionBackend`.
    pub fn live(backend: MultiHostSessionBackend) -> Self {
        Self::Live(Box::new(backend))
    }

    /// Creates an in-memory simulated session backend with synthetic remote Host statuses.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim(remote_statuses: BTreeMap<HostId, RemoteConnectionStatus>) -> Self {
        Self::Sim {
            backend: Box::new(SimSessionBackend::new()),
            remote_statuses,
        }
    }

    /// Borrows the inner `SimSessionBackend` when running in simulated mode.
    #[cfg(test)]
    pub fn as_sim(&self) -> Option<&SimSessionBackend> {
        match self {
            Self::Live(_) => None,
            Self::Sim { backend, .. } => Some(backend),
        }
    }

    /// Mutably borrows the inner `SimSessionBackend` when running in simulated mode.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn as_sim_mut(&mut self) -> Option<&mut SimSessionBackend> {
        match self {
            Self::Live(_) => None,
            Self::Sim { backend, .. } => Some(backend),
        }
    }

    /// Returns whether the local Host uses persistent `tmux -C` sessions.
    pub fn uses_local_tmux(&self) -> bool {
        match self {
            Self::Live(backend) => backend.uses_local_tmux(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => false,
        }
    }

    /// Returns a lock-free snapshot closure listing active local PTY root PIDs and owning `SessionId`s.
    pub fn active_pty_sessions_provider(&self) -> PtySessionPidProvider {
        match self {
            Self::Live(backend) => backend.active_pty_sessions_provider(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Arc::new(|| Some(owo_mux_core::ActivePtyPidSnapshot::default())),
        }
    }

    /// Registers a live remote SSH `tmux` backend under `host_id` (no-op in sim mode).
    pub fn add_remote_host(&mut self, host_id: HostId, remote: RemoteTmuxSessionBackend) {
        match self {
            Self::Live(backend) => backend.add_remote_host(host_id, remote),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => {
                let _ = (host_id, remote);
            }
        }
    }

    /// Unregisters a live remote SSH `tmux` backend by `host_id`, returning `None` in sim mode.
    pub fn remove_remote_host(&mut self, host_id: &HostId) -> Option<RemoteTmuxSessionBackend> {
        match self {
            Self::Live(backend) => backend.remove_remote_host(host_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim {
                remote_statuses, ..
            } => {
                remote_statuses.remove(host_id);
                None
            }
        }
    }

    /// Cleanly detaches all live local and remote `tmux -C` clients on shutdown (no-op in sim mode).
    pub fn shutdown_all_tmux_clients(&mut self) {
        match self {
            Self::Live(backend) => backend.shutdown_all_tmux_clients(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => {}
        }
    }

    /// Drains newly discovered `tmux` panes across live Hosts (always empty in sim mode).
    pub fn drain_discovered_panes(&mut self) -> Vec<DiscoveredRemotePane> {
        match self {
            Self::Live(backend) => backend.drain_discovered_panes(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Vec::new(),
        }
    }

    /// Binds an adopted live `tmux` pane to `session_id` (unsupported in sim mode).
    pub fn adopt_pane(
        &mut self,
        session_id: SessionId,
        discovered: &DiscoveredRemotePane,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.adopt_pane(session_id, discovered, size),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Err(CoreError::backend(
                "sim session backend",
                "adopt_pane is unsupported in simulated mode",
            )),
        }
    }

    /// Returns the `tmux` pane ID bound to `session_id`, if any (`None` in sim mode).
    pub fn session_tmux_pane_id(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Live(backend) => backend.session_tmux_pane_id(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => None,
        }
    }

    /// Returns `(DiscoveredRemotePane, is_remote)` for a `tmux`-backed Session (`None` in sim mode).
    pub fn session_pane_info(&self, session_id: SessionId) -> Option<(DiscoveredRemotePane, bool)> {
        match self {
            Self::Live(backend) => backend.session_pane_info(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => None,
        }
    }

    /// Returns the rolling echo latency of a remote-Host Session (`None` for local Sessions and in sim mode).
    pub fn echo_latency(&self, session_id: SessionId) -> Option<EchoLatencySummary> {
        match self {
            Self::Live(backend) => backend.echo_latency(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => None,
        }
    }

    /// Returns whether any live remote Host is configured to auto-adopt panes (`false` in sim mode).
    pub fn has_adopting_remote_hosts(&self) -> bool {
        match self {
            Self::Live(backend) => backend.has_adopting_remote_hosts(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => false,
        }
    }

    /// Returns live unattached remote `tmux` panes (empty in sim mode).
    pub fn remote_unattached_live_panes(&self) -> Vec<DiscoveredRemotePane> {
        match self {
            Self::Live(backend) => backend.remote_unattached_live_panes(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Vec::new(),
        }
    }

    /// Returns and clears the dirty flag for unattached remote `tmux` panes (`false` in sim mode).
    pub fn take_remote_unattached_dirty(&self) -> bool {
        match self {
            Self::Live(backend) => backend.take_remote_unattached_dirty(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => false,
        }
    }

    /// Returns whether every configured `tmux` Host has completed initial discovery (`true` in sim mode).
    pub fn are_all_tmux_hosts_settled(&self, adopted_synced_hosts: &HashSet<HostId>) -> bool {
        match self {
            Self::Live(backend) => backend.are_all_tmux_hosts_settled(adopted_synced_hosts),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => true,
        }
    }

    /// Lists configured `tmux`-backed Host IDs (empty in sim mode).
    pub fn configured_tmux_host_ids(&self) -> Vec<HostId> {
        match self {
            Self::Live(backend) => backend.configured_tmux_host_ids(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Vec::new(),
        }
    }

    /// Lists `tmux`-backed Host IDs that have completed initial pane sync (empty in sim mode).
    pub fn synced_tmux_host_ids(&self) -> Vec<HostId> {
        match self {
            Self::Live(backend) => backend.synced_tmux_host_ids(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { .. } => Vec::new(),
        }
    }

    /// Returns the live or synthetic SSH connection status for remote `host_id`.
    pub fn remote_connection_status(&self, host_id: &HostId) -> Option<RemoteConnectionStatus> {
        match self {
            Self::Live(backend) => backend.remote_connection_status(host_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim {
                remote_statuses, ..
            } => remote_statuses.get(host_id).cloned(),
        }
    }
}

impl SessionBackend for AppSessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.spawn_session(config),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.spawn_session(config),
        }
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.write_input(session_id, bytes),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.write_input(session_id, bytes),
        }
    }

    fn write_terminal_reply(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.write_terminal_reply(session_id, bytes),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.write_terminal_reply(session_id, bytes),
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.resize_session(session_id, size),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.resize_session(session_id, size),
        }
    }

    fn force_redraw_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.force_redraw_session(session_id, size),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.force_redraw_session(session_id, size),
        }
    }

    fn refresh_metadata(&mut self) {
        match self {
            Self::Live(backend) => backend.refresh_metadata(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.refresh_metadata(),
        }
    }

    fn mark_force_kill_on_close(&mut self, session_id: SessionId) {
        match self {
            Self::Live(backend) => backend.mark_force_kill_on_close(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.mark_force_kill_on_close(session_id),
        }
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.close_session(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.close_session(session_id),
        }
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        match self {
            Self::Live(backend) => backend.poll_events(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.poll_events(),
        }
    }

    fn poll_events_prioritized(
        &mut self,
        active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        match self {
            Self::Live(backend) => backend.poll_events_prioritized(active_session),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.poll_events_prioritized(active_session),
        }
    }

    fn poll_events_prioritized_with_secondary(
        &mut self,
        active_session: Option<SessionId>,
        secondary_active_session: Option<SessionId>,
    ) -> Vec<SessionOutputEvent> {
        match self {
            Self::Live(backend) => backend
                .poll_events_prioritized_with_secondary(active_session, secondary_active_session),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend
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
            Self::Live(backend) => {
                backend.notify_osc7_working_directory(session_id, working_directory, now_ms);
            }
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => {
                backend.notify_osc7_working_directory(session_id, working_directory, now_ms);
            }
        }
    }

    fn tracks_metadata_dirty(&self) -> bool {
        match self {
            Self::Live(backend) => backend.tracks_metadata_dirty(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.tracks_metadata_dirty(),
        }
    }

    fn take_metadata_dirty(&mut self) -> bool {
        match self {
            Self::Live(backend) => backend.take_metadata_dirty(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.take_metadata_dirty(),
        }
    }

    fn session_metadata_snapshot(&self, session_id: SessionId) -> SessionMetadataSnapshot {
        match self {
            Self::Live(backend) => backend.session_metadata_snapshot(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.session_metadata_snapshot(session_id),
        }
    }

    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        match self {
            Self::Live(backend) => backend.session_liveness(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.session_liveness(session_id),
        }
    }

    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Live(backend) => backend.session_working_directory(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.session_working_directory(session_id),
        }
    }

    fn session_foreground_command(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Live(backend) => backend.session_foreground_command(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.session_foreground_command(session_id),
        }
    }

    fn session_pane_title(&self, session_id: SessionId) -> Option<String> {
        match self {
            Self::Live(backend) => backend.session_pane_title(session_id),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim { backend, .. } => backend.session_pane_title(session_id),
        }
    }
}

/// Compile-time `TerminalBackend` adapter seam wrapping `GhosttyTerminalBackend` and (under
/// `test` / `feature = "sim-harness"`) `SimTerminalBackend` (`PROG-045`).
pub enum AppTerminalBackend {
    /// Production `libghostty-vt` terminal emulator backend.
    Live(GhosttyTerminalBackend),
    /// Pure-Rust in-memory terminal emulator double compiled strictly for tests and `sim-harness`.
    #[cfg(any(test, feature = "sim-harness"))]
    Sim(SimTerminalBackend),
}

impl AppTerminalBackend {
    /// Constructs a live `GhosttyTerminalBackend` wrapped in `AppTerminalBackend::Live`.
    pub fn new_live(size: TerminalSize) -> Result<Self, CoreError> {
        GhosttyTerminalBackend::new(size).map(Self::Live)
    }

    /// One-row snapshot of the row just past the viewport's top (`above`) or bottom edge, for pixel-smooth scrolling;
    /// `None` where no such row exists, and always on the sim backend.
    pub fn viewport_edge_row(&self, above: bool) -> Result<Option<TerminalSnapshot>, CoreError> {
        match self {
            Self::Live(backend) => backend.viewport_edge_row(above),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(_) => Ok(None),
        }
    }

    /// Constructs an in-memory `SimTerminalBackend` wrapped in `AppTerminalBackend::Sim`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn new_sim(size: TerminalSize) -> Result<Self, CoreError> {
        Ok(Self::Sim(SimTerminalBackend::new(size)))
    }
}

impl TerminalBackend for AppTerminalBackend {
    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.feed_bytes(bytes),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.feed_bytes(bytes),
        }
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.resize(size),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.resize(size),
        }
    }

    fn size(&self) -> TerminalSize {
        match self {
            Self::Live(backend) => backend.size(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.size(),
        }
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        match self {
            Self::Live(backend) => backend.snapshot(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.snapshot(),
        }
    }

    fn snapshot_shared(&mut self) -> Result<Arc<TerminalSnapshot>, CoreError> {
        match self {
            Self::Live(backend) => backend.snapshot_shared(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.snapshot_shared(),
        }
    }

    fn scroll_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        match self {
            Self::Live(backend) => backend.scroll_viewport(scroll),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.scroll_viewport(scroll),
        }
    }

    fn drain_events(&mut self) -> Vec<TerminalEvent> {
        match self {
            Self::Live(backend) => backend.drain_events(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.drain_events(),
        }
    }

    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.bracketed_paste_enabled(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.bracketed_paste_enabled(),
        }
    }

    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.application_cursor_keys_enabled(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.application_cursor_keys_enabled(),
        }
    }

    fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.focus_reporting_enabled(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.focus_reporting_enabled(),
        }
    }

    fn mouse_tracking_enabled(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.mouse_tracking_enabled(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.mouse_tracking_enabled(),
        }
    }

    fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.active_screen_is_alternate(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.active_screen_is_alternate(),
        }
    }

    fn viewport_is_active(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.viewport_is_active(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.viewport_is_active(),
        }
    }

    fn cursor_at_prompt(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.cursor_at_prompt(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.cursor_at_prompt(),
        }
    }

    fn cursor_pending_wrap(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.cursor_pending_wrap(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.cursor_pending_wrap(),
        }
    }

    fn alt_scroll_enabled(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.alt_scroll_enabled(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.alt_scroll_enabled(),
        }
    }

    fn encode_mouse_event(
        &mut self,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
    ) -> Result<Vec<u8>, CoreError> {
        match self {
            Self::Live(backend) => backend.encode_mouse_event(event, surface),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.encode_mouse_event(event, surface),
        }
    }

    fn kitty_keyboard_flags(&self) -> Result<u8, CoreError> {
        match self {
            Self::Live(backend) => backend.kitty_keyboard_flags(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.kitty_keyboard_flags(),
        }
    }

    fn encode_key_event(
        &mut self,
        event: &TerminalKeyEvent,
        option_as_alt: bool,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        match self {
            Self::Live(backend) => backend.encode_key_event(event, option_as_alt),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.encode_key_event(event, option_as_alt),
        }
    }

    fn encode_paste(&self, text: &str) -> Result<Vec<u8>, CoreError> {
        match self {
            Self::Live(backend) => backend.encode_paste(text),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.encode_paste(text),
        }
    }

    fn encode_focus_event(&self, focused: bool) -> Result<Option<Vec<u8>>, CoreError> {
        match self {
            Self::Live(backend) => backend.encode_focus_event(focused),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.encode_focus_event(focused),
        }
    }

    fn visible_text(&mut self) -> Result<String, CoreError> {
        match self {
            Self::Live(backend) => backend.visible_text(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.visible_text(),
        }
    }

    fn is_viewport_at_bottom(&self) -> Result<bool, CoreError> {
        match self {
            Self::Live(backend) => backend.is_viewport_at_bottom(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.is_viewport_at_bottom(),
        }
    }

    fn recent_text_lines(&mut self, max_lines: usize) -> Result<Vec<String>, CoreError> {
        match self {
            Self::Live(backend) => backend.recent_text_lines(max_lines),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.recent_text_lines(max_lines),
        }
    }

    fn hyperlink_at(&self, col: u16, row: u16) -> Result<Option<String>, CoreError> {
        match self {
            Self::Live(backend) => backend.hyperlink_at(col, row),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.hyperlink_at(col, row),
        }
    }

    fn output_block_at(&self, row: Option<u16>) -> Result<Option<String>, CoreError> {
        match self {
            Self::Live(backend) => backend.output_block_at(row),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.output_block_at(row),
        }
    }

    fn scrollback_text(
        &mut self,
        start: TerminalScrollbackPoint,
        end: TerminalScrollbackPoint,
    ) -> Result<Option<String>, CoreError> {
        match self {
            Self::Live(backend) => backend.scrollback_text(start, end),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.scrollback_text(start, end),
        }
    }

    fn apply_terminal_config(&mut self, config: &TerminalVtConfig) {
        match self {
            Self::Live(backend) => backend.apply_terminal_config(config),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(backend) => backend.apply_terminal_config(config),
        }
    }
}

/// Compile-time `PowerAssertion` adapter seam wrapping `MacOsPowerAssertion` and (under
/// `test` / `feature = "sim-harness"`) `SimPowerAssertion` (`PROG-045`).
pub enum AppPowerAssertion {
    /// Live macOS IOKit `IOPMAssertion` and CoreGraphics power/display adapter.
    Live(MacOsPowerAssertion),
    /// In-memory simulated power assertion double compiled strictly for tests and `sim-harness`.
    #[cfg(any(test, feature = "sim-harness"))]
    Sim(SimPowerAssertion),
}

impl AppPowerAssertion {
    /// Wraps a live `MacOsPowerAssertion`.
    pub fn live() -> Self {
        Self::Live(MacOsPowerAssertion::new())
    }

    /// Wraps an in-memory `SimPowerAssertion` initialized with `environment`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim(environment: PowerEnvironment) -> Self {
        Self::Sim(SimPowerAssertion::new(environment))
    }
}

impl PowerAssertion for AppPowerAssertion {
    fn acquire_idle_sleep_assertion(
        &mut self,
        reason: &str,
    ) -> Result<PowerAssertionHandle, CoreError> {
        match self {
            Self::Live(assertion) => assertion.acquire_idle_sleep_assertion(reason),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(assertion) => assertion.acquire_idle_sleep_assertion(reason),
        }
    }

    fn release_assertion(&mut self, handle: PowerAssertionHandle) -> Result<(), CoreError> {
        match self {
            Self::Live(assertion) => assertion.release_assertion(handle),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(assertion) => assertion.release_assertion(handle),
        }
    }

    fn probe_environment(&self) -> Result<PowerEnvironment, CoreError> {
        match self {
            Self::Live(assertion) => assertion.probe_environment(),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(assertion) => assertion.probe_environment(),
        }
    }
}

/// Compile-time `BellPlayer` adapter seam wrapping `MacOsBellPlayer` and (under
/// `test` / `feature = "sim-harness"`) `SimBellPlayer` (`PROG-045`).
pub(crate) enum AppBellPlayer {
    /// Live macOS AppKit `NSBeep()` audio bell player.
    Live(MacOsBellPlayer),
    /// Silent in-memory bell recorder compiled strictly for tests and `sim-harness`.
    #[cfg(any(test, feature = "sim-harness"))]
    Sim(SimBellPlayer),
}

impl AppBellPlayer {
    /// Wraps a live `MacOsBellPlayer`.
    pub(crate) const fn live() -> Self {
        Self::Live(MacOsBellPlayer::new())
    }

    /// Wraps a silent in-memory `SimBellPlayer`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub(crate) fn sim() -> Self {
        Self::Sim(SimBellPlayer::new())
    }
}

impl BellPlayer for AppBellPlayer {
    fn play_bell(&mut self, kind: ToastKind) {
        match self {
            Self::Live(player) => player.play_bell(kind),
            #[cfg(any(test, feature = "sim-harness"))]
            Self::Sim(player) => player.play_bell(kind),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use owo_mux_core::{
        BellPlayer, CoreError, HostId, PowerAssertion, PowerEnvironment, PowerSource,
        SessionBackend, SessionId, SessionSpawnConfig, TerminalBackend, TerminalSize, ToastKind,
    };

    use super::{AppBellPlayer, AppPowerAssertion, AppSessionBackend, AppTerminalBackend};
    use crate::remote_tmux::RemoteConnectionStatus;

    #[test]
    fn app_sim_adapters_forward_calls_without_live_os_side_effects() -> Result<(), CoreError> {
        let remote_id = HostId::new("devbox");
        let mut statuses = BTreeMap::new();
        statuses.insert(remote_id.clone(), RemoteConnectionStatus::Connected);

        let mut session_backend = AppSessionBackend::sim(statuses);
        assert!(!session_backend.uses_local_tmux());
        assert!(session_backend.are_all_tmux_hosts_settled(&HashSet::new()));
        assert_eq!(
            session_backend.remote_connection_status(&remote_id),
            Some(RemoteConnectionStatus::Connected)
        );

        let size = TerminalSize::new(80, 24, 8, 16)?;
        let session_id = SessionId::new(1);
        session_backend.spawn_session(SessionSpawnConfig {
            session_id,
            host_id: HostId::new("local"),
            title: Some("Alpha".into()),
            program: None,
            args: Vec::new(),
            working_directory: Some("/workspace/alpha".into()),
            initial_size: size,
            extra_env: Default::default(),
        })?;
        session_backend.write_input(session_id, b"status\n")?;
        let sim_ref = session_backend
            .as_sim()
            .ok_or_else(|| CoreError::backend("test", "expected sim session backend"))?;
        assert_eq!(sim_ref.written_input(session_id), Some(&b"status\n"[..]));

        let mut terminal = AppTerminalBackend::new_sim(size)?;
        terminal.feed_bytes(b"hello sim terminal")?;
        assert_eq!(terminal.visible_text()?, "hello sim terminal");

        // Forwarded #622 TerminalBackend input methods on AppTerminalBackend.
        assert_eq!(terminal.kitty_keyboard_flags()?, 0);
        terminal.feed_bytes(b"\x1b[>1u\x1b[?2004h\x1b[?1004h")?;
        assert_eq!(terminal.kitty_keyboard_flags()?, 1);
        let enter = owo_mux_core::TerminalKeyEvent::from_input(owo_mux_core::TerminalKeyInput {
            key: "enter".to_string(),
            key_char: None,
            modifiers: owo_mux_core::KeyModifiers {
                shift: true,
                ..owo_mux_core::KeyModifiers::default()
            },
        });
        assert_eq!(
            terminal.encode_key_event(&enter, false)?,
            Some(b"\x1b[13;2u".to_vec())
        );
        assert_eq!(terminal.encode_paste("hi")?, b"\x1b[200~hi\x1b[201~");
        assert_eq!(terminal.encode_focus_event(true)?, Some(b"\x1b[I".to_vec()));
        assert_eq!(terminal.encode_focus_event(false)?, Some(b"\x1b[O".to_vec()));

        let expected_env = PowerEnvironment {
            source: PowerSource::Ac,
            external_display_connected: true,
        };
        let mut power = AppPowerAssertion::sim(expected_env);
        let handle = power.acquire_idle_sleep_assertion("sim test")?;
        assert_eq!(power.probe_environment()?, expected_env);
        power.release_assertion(handle)?;

        let mut bell = AppBellPlayer::sim();
        bell.play_bell(ToastKind::NeedsAttention);
        match bell {
            AppBellPlayer::Sim(ref sim_bell) => {
                assert_eq!(sim_bell.played_kinds(), &[ToastKind::NeedsAttention]);
            }
            AppBellPlayer::Live(_) => {
                return Err(CoreError::backend("test", "expected sim bell player"));
            }
        }
        Ok(())
    }

    #[test]
    fn default_build_config_and_ship_script_never_enable_sim_harness() {
        let app_cargo = include_str!("../Cargo.toml");
        assert!(
            app_cargo.contains("default = [\"runtime-shaders\"]"),
            "owo-mux-app default features must never include sim-harness (PROG-045)"
        );
        assert!(
            app_cargo.contains("sim-harness = [\"owo-mux-core/sim\"]"),
            "owo-mux-app must gate sim-harness on owo-mux-core/sim (PROG-045)"
        );
        let ship_script = include_str!("../../../scripts/ship.sh");
        assert!(
            !ship_script.contains("sim-harness"),
            "scripts/ship.sh must never enable sim-harness (PROG-045)"
        );
    }
}
