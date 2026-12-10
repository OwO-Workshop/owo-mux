use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent_detect::{DetectedAgentKind, SessionAgentDetector};
use crate::artifact_discovery::{
    ArtifactStreamScanner, DiscoveredArtifact, DiscoveryContext, RawArtifactCandidate,
    SessionArtifacts, parse_osc8_artifact_candidate, scan_snapshot_wrapped_artifacts,
};
use crate::control::PtyStreamMode;
use crate::controller::{CockpitController, ExternalAppReleaseOutcome};
use crate::domain::{
    ExternalAppTarget, Host, HostId, PanelSlot, RightDrawerTab, SessionId, SessionIndicator,
    SessionShareMode, SessionStatus, SessionTelemetry, Ticket, TicketId,
};
use crate::error::CoreError;
use crate::input::{
    ClickCursorContext, ClickCursorTrigger, TerminalKeyAction, TerminalKeyEvent, TerminalKeyInput,
    TerminalMouseEvent, TerminalMouseSurface, encode_alt_scroll_bytes,
    encode_key_event_with_options, encode_paste_bytes, encode_primary_screen_cmd_shortcut,
};
use crate::owo_ui::{MuxBuiltInSurface, OwOUiWebViewTarget};
use crate::prompt_edit::{PromptShellState, plan_shell_click_cursor_bytes};
use crate::selection::TerminalCellPoint;
use crate::session_backend::{SessionBackend, SessionOutputEvent, SessionSpawnConfig};
use crate::state_detector::{SessionStateDetector, status_for_exit_code};
use crate::telemetry::{
    TELEMETRY_POLL_INTERVAL_MS, is_builtin_statusline_keyword, merge_session_telemetry,
};
use crate::viewport_observer::ViewportObserver;
use crate::terminal::{
    MAX_OSC52_CLIPBOARD_BYTES, ProgramStatusEvent, ProgramStatusState, ShellIntegrationEvent,
    TerminalBackend, TerminalEvent, TerminalScroll, TerminalScrollbackPoint, TerminalSize,
    TerminalSnapshot,
};
use crate::terminal_settings::{TerminalClipboardWritePolicy, TerminalVtConfig};
use crate::tickets::decode_working_directory_path;

/// Minimum interval between Layer 2 OS foreground process liveness polls (`tcgetpgrp`).
const LIVENESS_POLL_INTERVAL_MS: u64 = 500;
/// Minimum interval between OS/transport working-directory polls (`proc_pidinfo` / remote `tmux`).
pub const WORKING_DIRECTORY_POLL_INTERVAL_MS: u64 = 1_000;
/// Short grace window after pressing Enter during which an unchanged pre-Enter `foreground_job_active == false`
/// reading does not wipe a freshly emitted OSC 2 agent title before the async probe catches up (`PROG-051`).
const AGENT_POST_ENTER_LIVENESS_GRACE_MS: u64 = 1_200;
/// ASCII NUL byte ignored when classifying whether a PTY chunk carries non-bell output (`PROG-051`).
const ASCII_NUL: u8 = 0x00;
/// ASCII BEL byte ignored when classifying whether a PTY chunk carries non-bell output (`PROG-051`).
const ASCII_BEL: u8 = 0x07;
/// Maximum character count accepted for a Session title so Sidebar rows stay bounded (`PROG-051`).
pub const MAX_SESSION_TITLE_CHARS: usize = 128;
/// Maximum byte length retained per-Session while tracking typed input lines for `/rename` sync.
const MAX_INPUT_LINE_BUFFER_BYTES: usize = 1024;
/// Transient braille spinner frames and Claude Code's idle `✳` prefix stripped from the start of live terminal titles (`PROG-051`).
const TRANSIENT_TITLE_BRAILLE_SPINNERS: [char; 11] =
    ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '✳'];
/// Lowercase DNS/mDNS hostname suffixes treated as bare default `tmux #{pane_title}` / OSC hostnames (`PROG-051`).
const BARE_HOSTNAME_SUFFIXES: [&str; 13] = [
    ".local",
    ".localdomain",
    ".lan",
    ".internal",
    ".home.arpa",
    ".ts.net",
    ".attlocal.net",
    ".home",
    ".fios-router.home",
    ".fritz.box",
    ".localnet",
    ".home.local",
    ".corp",
];
/// Generic shell/default window or Session titles that should auto-name from CWD and not be pinned on tmux adoption (`PROG-051`).
const GENERIC_SHELL_TITLES: [&str; 12] = [
    "zsh", "bash", "sh", "fish", "tcsh", "dash", "ksh", "csh", "tmux", "login", "shell",
    "terminal",
];

/// Default bounded per-subscriber queue capacity for `PtyStreamHub` (`PROG-051`).
pub const PTY_STREAM_SUBSCRIBER_QUEUE_CAPACITY: usize = 256;

/// Non-blocking fan-out event pushed from `CockpitRuntime` to attached `ctl/pty_stream_attach` subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyStreamEvent {
    /// Raw PTY output bytes tapped from `SessionOutputEvent::Output`.
    Output(Vec<u8>),
    /// Host-owned terminal grid resize `(cols, rows)` from `resize_session`.
    Resize {
        /// New terminal width in columns.
        cols: u16,
        /// New terminal height in rows.
        rows: u16,
    },
    /// Target Session was closed or removed by the host.
    Closed,
}

/// Optional wakeup callback invoked after enqueuing a `PtyStreamEvent` or dropping a slow subscriber.
pub type PtyStreamWakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Optional callback invoked whenever a Session's effective `SessionShareMode` changes.
pub type ShareModeChangedCallback = Arc<dyn Fn(SessionId, SessionShareMode) + Send + Sync>;

/// Single registered `ctl/pty_stream_attach` subscriber inside `PtyStreamHub`.
struct PtyStreamSubscriberEntry {
    id: u64,
    mode: PtyStreamMode,
    peer_label: Option<String>,
    tx: SyncSender<PtyStreamEvent>,
    wake: Option<PtyStreamWakeCallback>,
}

/// Synchronized state owned by `PtyStreamHub`.
#[derive(Default)]
struct PtyStreamHubState {
    session_sizes: HashMap<SessionId, TerminalSize>,
    subscribers: HashMap<SessionId, Vec<PtyStreamSubscriberEntry>>,
    dropped_slow_ids: HashSet<u64>,
    effective_share_modes: HashMap<SessionId, SessionShareMode>,
    on_share_mode_changed: Option<ShareModeChangedCallback>,
}

impl PtyStreamHubState {
    /// Computes the highest-privilege active `SessionShareMode` for `session_id` (`Drive` > `Watch` > `None`).
    fn compute_share_mode(&self, session_id: SessionId) -> SessionShareMode {
        let Some(entries) = self.subscribers.get(&session_id) else {
            return SessionShareMode::None;
        };
        if let Some(driver) = entries.iter().rev().find(|e| e.mode == PtyStreamMode::Drive) {
            return SessionShareMode::Drive {
                peer_label: driver.peer_label.clone(),
            };
        }
        if let Some(watcher) = entries.iter().rev().find(|e| e.mode == PtyStreamMode::Watch) {
            return SessionShareMode::Watch {
                peer_label: watcher.peer_label.clone(),
            };
        }
        SessionShareMode::None
    }

    /// Reconciles `effective_share_modes[session_id]` and returns an optional `(callback, new_mode)` to invoke outside the lock.
    fn reconcile_share_mode(
        &mut self,
        session_id: SessionId,
    ) -> Option<(ShareModeChangedCallback, SessionShareMode)> {
        let next = self.compute_share_mode(session_id);
        let prev = self
            .effective_share_modes
            .get(&session_id)
            .cloned()
            .unwrap_or(SessionShareMode::None);
        if prev == next {
            return None;
        }
        if next == SessionShareMode::None {
            self.effective_share_modes.remove(&session_id);
        } else {
            self.effective_share_modes.insert(session_id, next.clone());
        }
        self.on_share_mode_changed
            .as_ref()
            .map(|cb| (Arc::clone(cb), next))
    }
}

/// Bounded, non-blocking PTY output and host-resize fan-out hub backing `ctl/pty_stream_attach`.
pub struct PtyStreamHub {
    queue_capacity: usize,
    next_subscriber_id: AtomicU64,
    total_subscribers: AtomicUsize,
    state: Mutex<PtyStreamHubState>,
}

impl PtyStreamHub {
    /// Creates an empty `PtyStreamHub` using `PTY_STREAM_SUBSCRIBER_QUEUE_CAPACITY`.
    pub fn new() -> Self {
        Self::with_capacity(PTY_STREAM_SUBSCRIBER_QUEUE_CAPACITY)
    }

    /// Creates an empty `PtyStreamHub` with an explicit bounded per-subscriber channel capacity (`>= 1`).
    pub fn with_capacity(queue_capacity: usize) -> Self {
        Self {
            queue_capacity: queue_capacity.max(1),
            next_subscriber_id: AtomicU64::new(1),
            total_subscribers: AtomicUsize::new(0),
            state: Mutex::new(PtyStreamHubState::default()),
        }
    }

    /// Registers a callback invoked outside the hub lock whenever a Session's effective `SessionShareMode` changes.
    pub fn set_share_mode_listener(&self, callback: ShareModeChangedCallback) {
        let mut state = self.lock_state();
        state.on_share_mode_changed = Some(callback);
    }

    /// Records a newly created or adopted PTY Session's initial `(cols, rows)` dimensions.
    pub fn register_session(&self, session_id: SessionId, initial_size: TerminalSize) {
        let mut state = self.lock_state();
        state.session_sizes.insert(session_id, initial_size);
    }

    /// Removes a closed Session, notifies attached subscribers with `PtyStreamEvent::Closed`, and clears its share mode.
    pub fn remove_session(&self, session_id: SessionId) {
        let (wakes, mode_update) = {
            let mut state = self.lock_state();
            state.session_sizes.remove(&session_id);
            let mut wakes = Vec::new();
            if let Some(entries) = state.subscribers.remove(&session_id) {
                self.total_subscribers
                    .fetch_sub(entries.len(), Ordering::Relaxed);
                for entry in entries {
                    let _ = entry.tx.try_send(PtyStreamEvent::Closed);
                    if let Some(wake) = entry.wake {
                        wakes.push(wake);
                    }
                }
            }
            let mode_update = state.reconcile_share_mode(session_id);
            (wakes, mode_update)
        };
        for wake in wakes {
            wake();
        }
        if let Some((cb, mode)) = mode_update {
            cb(session_id, mode);
        }
    }

    /// Returns the current effective `SessionShareMode` for `session_id`.
    pub fn effective_share_mode(&self, session_id: SessionId) -> SessionShareMode {
        let state = self.lock_state();
        state.compute_share_mode(session_id)
    }

    /// Attaches a new bounded subscriber for `session_id`, returning `(subscription, initial_size)` or `None` if unknown.
    pub fn subscribe(
        self: &Arc<Self>,
        session_id: SessionId,
        mode: PtyStreamMode,
        peer_label: Option<String>,
        wake: Option<PtyStreamWakeCallback>,
    ) -> Option<(PtyStreamSubscription, TerminalSize)> {
        let (subscription, initial_size, mode_update) = {
            let mut state = self.lock_state();
            let initial_size = *state.session_sizes.get(&session_id)?;
            let id = self.next_subscriber_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = mpsc::sync_channel(self.queue_capacity);
            state
                .subscribers
                .entry(session_id)
                .or_default()
                .push(PtyStreamSubscriberEntry {
                    id,
                    mode,
                    peer_label,
                    tx,
                    wake,
                });
            self.total_subscribers.fetch_add(1, Ordering::Relaxed);
            let mode_update = state.reconcile_share_mode(session_id);
            let subscription = PtyStreamSubscription {
                hub: Arc::clone(self),
                session_id,
                subscriber_id: id,
                rx,
            };
            (subscription, initial_size, mode_update)
        };
        if let Some((cb, next_mode)) = mode_update {
            cb(session_id, next_mode);
        }
        Some((subscription, initial_size))
    }

    /// Elevates or updates an existing subscriber's mode and optional peer label (for example `Watch -> Drive`).
    pub fn update_subscriber_mode(
        &self,
        session_id: SessionId,
        subscriber_id: u64,
        mode: PtyStreamMode,
        peer_label: Option<String>,
    ) -> bool {
        let (updated, mode_update) = {
            let mut state = self.lock_state();
            let mut updated = false;
            if let Some(entries) = state.subscribers.get_mut(&session_id)
                && let Some(entry) = entries.iter_mut().find(|e| e.id == subscriber_id)
            {
                entry.mode = mode;
                if peer_label.is_some() {
                    entry.peer_label = peer_label;
                }
                updated = true;
            }
            let mode_update = if updated {
                state.reconcile_share_mode(session_id)
            } else {
                None
            };
            (updated, mode_update)
        };
        if let Some((cb, next_mode)) = mode_update {
            cb(session_id, next_mode);
        }
        updated
    }

    /// Publishes a host-owned `(cols, rows)` resize event, dropping any slow subscriber without blocking.
    pub fn publish_resize(&self, session_id: SessionId, new_size: TerminalSize) {
        let (wakes, mode_update) = {
            let mut state = self.lock_state();
            state.session_sizes.insert(session_id, new_size);
            if self.total_subscribers.load(Ordering::Relaxed) == 0 {
                return;
            }
            self.broadcast_locked(
                &mut state,
                session_id,
                PtyStreamEvent::Resize {
                    cols: new_size.cols(),
                    rows: new_size.rows(),
                },
            )
        };
        for wake in wakes {
            wake();
        }
        if let Some((cb, next_mode)) = mode_update {
            cb(session_id, next_mode);
        }
    }

    /// Publishes raw PTY output bytes from `SessionOutputEvent::Output`, dropping slow subscribers without stalling VT processing.
    pub fn publish_output(&self, session_id: SessionId, bytes: &[u8]) {
        if bytes.is_empty() || self.total_subscribers.load(Ordering::Relaxed) == 0 {
            return;
        }
        let (wakes, mode_update) = {
            let mut state = self.lock_state();
            if !state.subscribers.contains_key(&session_id) {
                return;
            }
            self.broadcast_locked(&mut state, session_id, PtyStreamEvent::Output(bytes.to_vec()))
        };
        for wake in wakes {
            wake();
        }
        if let Some((cb, next_mode)) = mode_update {
            cb(session_id, next_mode);
        }
    }

    /// Returns `true` and consumes the flag when `subscriber_id` was evicted for backpressure.
    pub fn take_dropped_for_backpressure(&self, subscriber_id: u64) -> bool {
        let mut state = self.lock_state();
        state.dropped_slow_ids.remove(&subscriber_id)
    }

    /// Closes and wakes every active PTY stream subscriber during control-socket shutdown.
    pub fn shutdown(&self) {
        let (wakes, mode_updates) = {
            let mut state = self.lock_state();
            let drained: Vec<(SessionId, Vec<PtyStreamSubscriberEntry>)> =
                state.subscribers.drain().collect();
            let mut wakes = Vec::new();
            let mut mode_updates = Vec::new();
            let mut removed = 0usize;
            for (session_id, entries) in drained {
                removed += entries.len();
                for entry in entries {
                    let _ = entry.tx.try_send(PtyStreamEvent::Closed);
                    if let Some(wake) = entry.wake {
                        wakes.push(wake);
                    }
                }
                if let Some((cb, next_mode)) = state.reconcile_share_mode(session_id) {
                    mode_updates.push((cb, session_id, next_mode));
                }
            }
            if removed > 0 {
                self.total_subscribers.fetch_sub(removed, Ordering::Relaxed);
            }
            (wakes, mode_updates)
        };
        for wake in wakes {
            wake();
        }
        for (cb, session_id, next_mode) in mode_updates {
            cb(session_id, next_mode);
        }
    }

    /// Non-blockingly fans out `event` to all subscribers of `session_id`, pruning disconnected and slow subscribers.
    fn broadcast_locked(
        &self,
        state: &mut PtyStreamHubState,
        session_id: SessionId,
        event: PtyStreamEvent,
    ) -> (
        Vec<PtyStreamWakeCallback>,
        Option<(ShareModeChangedCallback, SessionShareMode)>,
    ) {
        let mut wakes = Vec::new();
        let mut removed_count = 0usize;
        let mut dropped_slow = Vec::new();
        if let Some(entries) = state.subscribers.get_mut(&session_id) {
            entries.retain(|entry| match entry.tx.try_send(event.clone()) {
                Ok(()) => {
                    if let Some(wake) = &entry.wake {
                        wakes.push(Arc::clone(wake));
                    }
                    true
                }
                Err(TrySendError::Full(_)) => {
                    removed_count += 1;
                    dropped_slow.push(entry.id);
                    if let Some(wake) = &entry.wake {
                        wakes.push(Arc::clone(wake));
                    }
                    false
                }
                Err(TrySendError::Disconnected(_)) => {
                    removed_count += 1;
                    false
                }
            });
            if entries.is_empty() {
                state.subscribers.remove(&session_id);
            }
        }
        for id in dropped_slow {
            state.dropped_slow_ids.insert(id);
        }
        if removed_count > 0 {
            self.total_subscribers
                .fetch_sub(removed_count, Ordering::Relaxed);
        }
        let mode_update = if removed_count > 0 {
            state.reconcile_share_mode(session_id)
        } else {
            None
        };
        (wakes, mode_update)
    }

    /// Removes `subscriber_id` on drop and reconciles `SessionShareMode` back to `None` when empty.
    fn unsubscribe(&self, session_id: SessionId, subscriber_id: u64) {
        let mode_update = {
            let mut state = self.lock_state();
            state.dropped_slow_ids.remove(&subscriber_id);
            let mut removed = false;
            if let Some(entries) = state.subscribers.get_mut(&session_id) {
                let before = entries.len();
                entries.retain(|entry| entry.id != subscriber_id);
                if entries.len() < before {
                    removed = true;
                    self.total_subscribers
                        .fetch_sub(before - entries.len(), Ordering::Relaxed);
                }
                if entries.is_empty() {
                    state.subscribers.remove(&session_id);
                }
            }
            if removed {
                state.reconcile_share_mode(session_id)
            } else {
                None
            }
        };
        if let Some((cb, next_mode)) = mode_update {
            cb(session_id, next_mode);
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PtyStreamHubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for PtyStreamHub {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII subscription handle for `ctl/pty_stream_attach` that auto-clears share state on drop.
pub struct PtyStreamSubscription {
    hub: Arc<PtyStreamHub>,
    session_id: SessionId,
    subscriber_id: u64,
    rx: Receiver<PtyStreamEvent>,
}

impl PtyStreamSubscription {
    /// Non-blocking poll for the next `PtyStreamEvent`.
    pub fn try_recv(&self) -> Result<PtyStreamEvent, TryRecvError> {
        self.rx.try_recv()
    }

    /// Blocking receive for the next `PtyStreamEvent` (returns `None` when closed or evicted).
    pub fn recv(&self) -> Option<PtyStreamEvent> {
        self.rx.recv().ok()
    }

    /// Returns `true` if this subscription was evicted by the hub due to backpressure.
    pub fn was_dropped_for_backpressure(&self) -> bool {
        self.hub.take_dropped_for_backpressure(self.subscriber_id)
    }

    /// Elevates or updates this subscription's share mode in place (for example `Watch -> Drive`).
    pub fn update_mode(&self, mode: PtyStreamMode, peer_label: Option<String>) -> bool {
        self.hub
            .update_subscriber_mode(self.session_id, self.subscriber_id, mode, peer_label)
    }
}

impl Drop for PtyStreamSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.session_id, self.subscriber_id);
    }
}

/// Factory function creating a `TerminalBackend` sized to the current viewport.
pub type TerminalFactory<T> = fn(TerminalSize) -> Result<T, CoreError>;

/// Granular change flags reported by `CockpitRuntime::pump_events_detailed_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PumpOutcome {
    /// `true` when the active Session's terminal viewport received output bytes or exited/errored.
    pub active_terminal_dirty: bool,
    /// `true` when the persistent OwO Helper Session received output bytes or exited/errored.
    pub helper_terminal_dirty: bool,
    /// `true` when any Session's sidebar/chrome state (status, title, CWD, telemetry, attention, exit) changed.
    pub chrome_dirty: bool,
    /// `true` when any non-active background Session received output bytes during this pump.
    pub background_output: bool,
    /// Total PTY output bytes processed during this pump (populated strictly when `debug_mode == true`).
    pub pty_bytes_processed: usize,
    /// Duration in microseconds of the most recent VT `feed_bytes` call during this pump (populated strictly when `debug_mode == true`).
    pub last_vt_parse_us: u32,
}

impl PumpOutcome {
    /// Returns `true` when the desktop shell needs a GPUI frame repaint (active terminal or chrome changed).
    pub const fn needs_ui_repaint(self) -> bool {
        self.active_terminal_dirty || self.chrome_dirty
    }

    /// Returns `true` when any event was processed or state changed (preserves legacy `pump_events_at` semantics).
    pub const fn any_event_or_change(self) -> bool {
        self.active_terminal_dirty
            || self.helper_terminal_dirty
            || self.chrome_dirty
            || self.background_output
    }
}

/// Orchestrates `CockpitController`, `SessionBackend`, per-Session `TerminalBackend` instances,
/// and 4-layer zero-prompt-injection `SessionStateDetector` state machines.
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
    detectors: HashMap<SessionId, SessionStateDetector>,
    agent_detectors: HashMap<SessionId, SessionAgentDetector>,
    reported_focus: HashMap<SessionId, bool>,
    shell_integration_sessions: HashSet<SessionId>,
    last_backend_working_directories: HashMap<SessionId, String>,
    last_backend_pane_titles: HashMap<SessionId, String>,
    last_synced_pane_titles: HashMap<SessionId, String>,
    last_terminal_normalized_title: HashMap<SessionId, String>,
    input_line_buffers: HashMap<SessionId, String>,
    agent_enter_grace_until_ms: HashMap<SessionId, u64>,
    osc_telemetry: HashMap<SessionId, SessionTelemetry>,
    footer_telemetry: HashMap<SessionId, SessionTelemetry>,
    fallback_context_percent: HashMap<SessionId, u8>,
    extra_telemetry_keywords: Vec<String>,
    telemetry_dirty_sessions: HashSet<SessionId>,
    artifact_scanners: HashMap<SessionId, ArtifactStreamScanner>,
    discovered_artifacts: HashMap<SessionId, SessionArtifacts>,
    artifact_dirty_sessions: HashSet<SessionId>,
    next_artifact_seq: u64,
    idle_shell_sessions: HashSet<SessionId>,
    last_foreground_job_active: HashMap<SessionId, bool>,
    pending_clipboard_write: Option<String>,
    deferred_errors: Vec<CoreError>,
    terminal_factory: TerminalFactory<T>,
    terminal_vt_config: Option<TerminalVtConfig>,
    option_as_alt: bool,
    viewport_size: TerminalSize,
    window_focused: bool,
    helper_prioritized: bool,
    last_timestamp_ms: u64,
    last_liveness_poll_ms: Option<u64>,
    last_working_directory_poll_ms: Option<u64>,
    last_telemetry_poll_ms: Option<u64>,
    last_artifact_scan_ms: Option<u64>,
    pty_stream_hub: Arc<PtyStreamHub>,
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
            detectors: HashMap::new(),
            agent_detectors: HashMap::new(),
            reported_focus: HashMap::new(),
            shell_integration_sessions: HashSet::new(),
            last_backend_working_directories: HashMap::new(),
            last_backend_pane_titles: HashMap::new(),
            last_synced_pane_titles: HashMap::new(),
            last_terminal_normalized_title: HashMap::new(),
            input_line_buffers: HashMap::new(),
            agent_enter_grace_until_ms: HashMap::new(),
            osc_telemetry: HashMap::new(),
            footer_telemetry: HashMap::new(),
            fallback_context_percent: HashMap::new(),
            extra_telemetry_keywords: Vec::new(),
            telemetry_dirty_sessions: HashSet::new(),
            artifact_scanners: HashMap::new(),
            discovered_artifacts: HashMap::new(),
            artifact_dirty_sessions: HashSet::new(),
            next_artifact_seq: 0,
            idle_shell_sessions: HashSet::new(),
            last_foreground_job_active: HashMap::new(),
            pending_clipboard_write: None,
            deferred_errors: Vec::new(),
            terminal_factory,
            terminal_vt_config: None,
            option_as_alt: true,
            viewport_size,
            window_focused: true,
            helper_prioritized: false,
            last_timestamp_ms: 0,
            last_liveness_poll_ms: None,
            last_working_directory_poll_ms: None,
            last_telemetry_poll_ms: None,
            last_artifact_scan_ms: None,
            pty_stream_hub: Arc::new(PtyStreamHub::new()),
        }
    }

    /// Returns the shared non-blocking PTY output/resize fan-out hub backing `ctl/pty_stream_attach`.
    pub fn pty_stream_hub(&self) -> Arc<PtyStreamHub> {
        Arc::clone(&self.pty_stream_hub)
    }

    /// Updates a Session's active external PTY share mode (`None`, `Watch`, or `Drive`), returning `true` when it changed.
    pub fn set_session_share_mode(
        &mut self,
        session_id: SessionId,
        share_mode: SessionShareMode,
    ) -> Result<bool, CoreError> {
        self.controller
            .set_session_share_mode(session_id, share_mode)
    }

    /// Forwards raw `stdin` bytes from an approved `Drive`-mode `ctl/pty_stream_attach` peer to `write_input`.
    pub fn write_stream_stdin(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.write_user_input(session_id, bytes)
    }

    /// Returns the configured identifier of the local Host running this runtime.
    pub fn local_host_id(&self) -> &HostId {
        &self.local_host_id
    }

    /// Returns a read-only view of the underlying `CockpitController`.
    pub fn controller(&self) -> &CockpitController {
        &self.controller
    }

    /// Returns whether developer Debug Mode is currently active on the underlying `CockpitController`.
    pub const fn debug_mode(&self) -> bool {
        self.controller.debug_mode()
    }

    /// Sets whether the docked OwO Helper PTY is currently visible and should share foreground
    /// poll priority and thread QoS alongside the active center-stage Session.
    pub const fn set_helper_prioritized(&mut self, prioritized: bool) {
        self.helper_prioritized = prioritized;
    }

    /// Updates developer Debug Mode on the underlying `CockpitController`, returning `true` when the flag changed.
    pub fn set_debug_mode(&mut self, enabled: bool) -> bool {
        self.controller.set_debug_mode(enabled)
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

    /// Returns a read-only reference to the `TerminalBackend` backing `session_id`, if present.
    pub fn terminal(&self, session_id: SessionId) -> Option<&T> {
        self.terminals.get(&session_id)
    }

    /// Returns the active `TerminalVtConfig` fanned out to live and newly spawned terminals, if set.
    pub fn terminal_vt_config(&self) -> Option<&TerminalVtConfig> {
        self.terminal_vt_config.as_ref()
    }

    /// Applies `config` live to every active terminal and retains it for all future spawned or adopted Sessions.
    pub fn apply_terminal_config(&mut self, config: TerminalVtConfig) {
        for terminal in self.terminals.values_mut() {
            terminal.apply_terminal_config(&config);
        }
        self.terminal_vt_config = Some(config);
    }

    /// Controls whether macOS Option (`alt`) sends Meta/ESC chords (`true`) or composed layout characters (`false`).
    pub fn set_option_as_alt(&mut self, enabled: bool) {
        self.option_as_alt = enabled;
    }

    /// Returns whether macOS Option (`alt`) is currently treated as Meta/Alt for key encoding.
    pub const fn option_as_alt(&self) -> bool {
        self.option_as_alt
    }

    /// Returns whether the active `Running` Session is currently inside post-Enter thinking grace or actively bursting.
    pub fn active_session_running_phase(
        &self,
        now_ms: u64,
    ) -> crate::terminal_bridge::ActiveRunningPhase {
        let Some(active_id) = self.controller.active_session_id() else {
            return crate::terminal_bridge::ActiveRunningPhase::Working;
        };
        if self
            .detectors
            .get(&active_id)
            .is_some_and(|detector| detector.is_thinking_grace(now_ms))
        {
            crate::terminal_bridge::ActiveRunningPhase::Thinking
        } else {
            crate::terminal_bridge::ActiveRunningPhase::Working
        }
    }

    /// Registers an additional Host (for example a remote SSH Host loaded from `config.toml`).
    pub fn register_host(&mut self, host: Host) -> Result<(), CoreError> {
        self.controller.register_host(host)
    }

    /// Unregisters a remote SSH Host, detaching local controller/runtime state for any Sessions on that Host
    /// without invoking `SessionBackend::close_session` so remote `tmux` panes stay alive.
    pub fn unregister_remote_host(
        &mut self,
        host_id: &HostId,
    ) -> Result<Vec<SessionId>, CoreError> {
        let target_host = self
            .controller
            .hosts()
            .iter()
            .find(|host| &host.id == host_id)
            .ok_or_else(|| CoreError::UnknownHost(host_id.clone()))?;
        if !matches!(target_host.kind, crate::domain::HostKind::RemoteSsh { .. }) {
            return Err(CoreError::backend(
                "unregister host",
                format!("cannot remove non-remote host: {host_id}"),
            ));
        }
        let detached_session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .filter(|session| &session.host_id == host_id)
            .map(|session| session.id)
            .collect();
        for &session_id in &detached_session_ids {
            self.controller.close_session(session_id)?;
            self.remove_session_local_state(session_id);
        }
        self.controller.unregister_host(host_id)?;
        self.reconcile_all_focus_deferred();
        Ok(detached_session_ids)
    }

    /// Adopts an already-running local or remote `tmux` Session, registers its `SessionStateDetector`, and preserves active focus.
    pub fn adopt_session(
        &mut self,
        host_id: &HostId,
        title: String,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        let normalized_dir = working_directory
            .as_deref()
            .and_then(decode_working_directory_path);
        let previous_active = self.controller.active_session_id();
        let session_id = self
            .controller
            .create_session(host_id, title, normalized_dir)?;

        let mut terminal = match (self.terminal_factory)(self.viewport_size) {
            Ok(terminal) => terminal,
            Err(err) => {
                self.controller
                    .rollback_created_session(session_id, previous_active);
                return Err(err);
            }
        };
        if let Some(config) = &self.terminal_vt_config {
            terminal.apply_terminal_config(config);
        }

        if let Some(prev_id) = previous_active {
            self.controller.focus_session(prev_id)?;
        }
        let effectively_focused = self.is_session_effectively_focused(session_id);
        self.terminals.insert(session_id, terminal);
        self.pty_stream_hub
            .register_session(session_id, self.viewport_size);
        self.detectors
            .insert(session_id, SessionStateDetector::new(effectively_focused));
        self.agent_detectors
            .insert(session_id, SessionAgentDetector::new());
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
        let normalized_dir = working_directory
            .as_deref()
            .and_then(decode_working_directory_path);
        let previous_active = self.controller.active_session_id();
        let session_id =
            self.controller
                .create_session(host_id, title.clone(), normalized_dir.clone())?;

        let mut terminal = match (self.terminal_factory)(self.viewport_size) {
            Ok(terminal) => terminal,
            Err(err) => {
                self.controller
                    .rollback_created_session(session_id, previous_active);
                return Err(err);
            }
        };
        if let Some(config) = &self.terminal_vt_config {
            terminal.apply_terminal_config(config);
        }

        let spawn_result = self.session_backend.spawn_session(SessionSpawnConfig {
            session_id,
            host_id: host_id.clone(),
            title: Some(title),
            program,
            args,
            working_directory: normalized_dir,
            initial_size: self.viewport_size,
        });

        if let Err(err) = spawn_result {
            self.controller
                .rollback_created_session(session_id, previous_active);
            return Err(err);
        }

        self.terminals.insert(session_id, terminal);
        self.pty_stream_hub
            .register_session(session_id, self.viewport_size);
        self.detectors
            .insert(session_id, SessionStateDetector::new(self.window_focused));
        self.agent_detectors
            .insert(session_id, SessionAgentDetector::new());
        // Isolate background focus-write failures so an unrelated dying PTY never aborts spawn.
        self.reconcile_all_focus_deferred();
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

    /// Focuses or creates the local `owo ui` webview Session for `target` without spawning a PTY;
    /// returns the Session and whether it was created.
    pub fn open_webview_session(
        &mut self,
        target: OwOUiWebViewTarget,
    ) -> Result<(SessionId, bool), CoreError> {
        let host_id = self.local_host_id.clone();
        let opened = self.controller.open_webview_session(&host_id, target)?;
        self.reconcile_all_focus_deferred();
        Ok(opened)
    }

    /// Focuses or creates the local built-in `owo-mux://` webview Session for `surface` without
    /// spawning a PTY; returns the Session and whether it was created.
    pub fn open_built_in_webview_session(
        &mut self,
        surface: MuxBuiltInSurface,
    ) -> Result<(SessionId, bool), CoreError> {
        let host_id = self.local_host_id.clone();
        let opened = self
            .controller
            .open_built_in_webview_session(&host_id, surface)?;
        self.reconcile_all_focus_deferred();
        Ok(opened)
    }

    /// Registers or idempotently updates a generic external desktop app Session on the local Host
    /// without spawning a PTY, `tmux` pane, or VT terminal instance.
    pub fn register_external_app_session(
        &mut self,
        title: String,
        target: ExternalAppTarget,
        folder: Option<&str>,
    ) -> Result<SessionId, CoreError> {
        let host_id = self.local_host_id.clone();
        self.controller
            .register_external_app_session(&host_id, title, target, folder)
    }

    /// Adopts an existing Session in-place as a docked External App Session, preserving its Sidebar
    /// position, Buddy, and folder (unless `folder` is explicitly provided), focusing it cleanly,
    /// and reconciling DECSET 1004 focus state.
    pub fn adopt_external_app_session(
        &mut self,
        target_id: SessionId,
        title: String,
        target: ExternalAppTarget,
        folder: Option<&str>,
    ) -> Result<SessionId, CoreError> {
        let adopted_id = self
            .controller
            .adopt_external_app_session(target_id, title, target, folder)?;
        self.reconcile_all_focus_deferred();
        Ok(adopted_id)
    }

    /// Detaches an external app from an adopted PTY Session (restoring its saved title and PTY
    /// rendering), closes a pure non-PTY external app Session cleanly, or returns an idempotent
    /// no-op for an unadopted PTY Session.
    pub fn release_external_app_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<ExternalAppReleaseOutcome, CoreError> {
        let session = self
            .controller
            .session(session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        let is_pure_external = session.is_external_app()
            && !session.is_adopted_external_app()
            && !self.terminals.contains_key(&session_id);
        if is_pure_external {
            self.close_session(session_id)?;
            return Ok(ExternalAppReleaseOutcome {
                session_id,
                released: true,
                closed: true,
            });
        }
        let outcome = self.controller.release_external_app_session(session_id)?;
        if outcome.released {
            self.reconcile_all_focus_deferred();
        }
        Ok(outcome)
    }

    /// Automatically releases any adopted PTY Sessions whose tracked external app `pid` is no
    /// longer alive according to `is_pid_alive`, returning the released `SessionId`s.
    ///
    /// Pure non-PTY external app Sessions are left untouched so users do not miss crash/error
    /// status on standalone external app rows.
    pub fn release_dead_adopted_external_apps<F>(&mut self, mut is_pid_alive: F) -> Vec<SessionId>
    where
        F: FnMut(u32) -> bool,
    {
        let dead_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .filter(|session| session.is_adopted_external_app())
            .filter_map(|session| {
                let pid = session.external_app.as_ref()?.pid?;
                (!is_pid_alive(pid)).then_some(session.id)
            })
            .collect();
        let mut released = Vec::new();
        for session_id in dead_ids {
            if let Ok(outcome) = self.release_external_app_session(session_id)
                && outcome.released
            {
                released.push(session_id);
            }
        }
        released
    }

    /// Explicitly sets a Session's live status and optional custom Sidebar subtitle, updating
    /// `unread_attention` based on whether the Session is effectively focused.
    pub fn set_session_status_with_subtitle(
        &mut self,
        session_id: SessionId,
        status: SessionStatus,
        subtitle: Option<&str>,
    ) -> Result<(), CoreError> {
        self.set_session_status_with_options(session_id, status, subtitle, None)
    }

    /// Explicitly sets a Session's live status, optional custom Sidebar subtitle, and optional
    /// generic indicator (`None` leaves the existing indicator unchanged).
    pub fn set_session_status_with_options(
        &mut self,
        session_id: SessionId,
        status: SessionStatus,
        subtitle: Option<&str>,
        indicator: Option<SessionIndicator>,
    ) -> Result<(), CoreError> {
        if let Some(raw_subtitle) = subtitle {
            self.controller
                .set_session_subtitle(session_id, Some(raw_subtitle))?;
        }
        let is_focused = self.is_session_effectively_focused(session_id);
        self.controller
            .set_session_status_with_focus(session_id, status, is_focused)?;
        if let Some(next_indicator) = indicator {
            self.controller
                .set_session_indicator(session_id, next_indicator)?;
        }
        Ok(())
    }

    /// Drops all per-Session runtime state maps for `session_id` (`RULE-027`).
    fn remove_session_local_state(&mut self, session_id: SessionId) {
        self.terminals.remove(&session_id);
        self.detectors.remove(&session_id);
        self.agent_detectors.remove(&session_id);
        self.reported_focus.remove(&session_id);
        self.shell_integration_sessions.remove(&session_id);
        self.last_backend_working_directories.remove(&session_id);
        self.last_backend_pane_titles.remove(&session_id);
        self.last_synced_pane_titles.remove(&session_id);
        self.last_terminal_normalized_title.remove(&session_id);
        self.input_line_buffers.remove(&session_id);
        self.agent_enter_grace_until_ms.remove(&session_id);
        self.osc_telemetry.remove(&session_id);
        self.footer_telemetry.remove(&session_id);
        self.fallback_context_percent.remove(&session_id);
        self.telemetry_dirty_sessions.remove(&session_id);
        self.artifact_scanners.remove(&session_id);
        self.discovered_artifacts.remove(&session_id);
        self.artifact_dirty_sessions.remove(&session_id);
        self.idle_shell_sessions.remove(&session_id);
        self.last_foreground_job_active.remove(&session_id);
        self.pty_stream_hub.remove_session(session_id);
    }

    /// Closes a Session cleanly across controller, PTY backend, detector, and terminal engine.
    pub fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.controller.close_session(session_id)?;
        self.remove_session_local_state(session_id);
        let close_result = match self.session_backend.close_session(session_id) {
            Ok(()) | Err(CoreError::UnknownSession(_)) => Ok(()),
            Err(err) => Err(err),
        };
        self.reconcile_all_focus_deferred();
        close_result
    }

    /// Moves `session_id` to `target_index` (clamped to the last valid slot) in Sidebar display order without changing active focus.
    pub fn reorder_session(
        &mut self,
        session_id: SessionId,
        target_index: usize,
    ) -> Result<bool, CoreError> {
        self.controller.reorder_session(session_id, target_index)
    }

    /// Restores persisted Sidebar Session folders onto the controller before local/remote Sessions attach.
    pub fn restore_folders(&mut self, folders: Vec<crate::domain::SessionFolder>) {
        self.controller.restore_folders(folders);
    }

    /// Associates a validated `[agents.<id>]` profile identifier with `session_id`, or clears it when `None`.
    pub fn set_session_agent_profile(
        &mut self,
        session_id: SessionId,
        agent_profile: Option<String>,
    ) -> Result<(), CoreError> {
        self.controller
            .set_session_agent_profile(session_id, agent_profile)
    }

    /// Updates a Session's discovered coding agent session/conversation ID, returning `true` when it changed.
    pub fn set_session_agent_session_id(
        &mut self,
        session_id: SessionId,
        agent_session_id: Option<String>,
    ) -> Result<bool, CoreError> {
        self.controller
            .set_session_agent_session_id(session_id, agent_session_id)
    }

    /// Marks or clears `session_id` as the dedicated OwO Helper session.
    pub fn set_session_helper(
        &mut self,
        session_id: SessionId,
        is_helper: bool,
    ) -> Result<(), CoreError> {
        self.controller.set_session_helper(session_id, is_helper)
    }

    /// Clears the Center Stage active Session selection (`active_session_id = None`).
    pub fn clear_active_session(&mut self) {
        self.controller.clear_active_session();
    }

    /// Creates a new expanded Sidebar folder with a validated name.
    pub fn create_folder(
        &mut self,
        name: impl Into<String>,
    ) -> Result<crate::domain::SessionFolder, CoreError> {
        self.controller.create_folder(name)
    }

    /// Renames an existing Sidebar folder with a validated non-empty name.
    pub fn rename_folder(
        &mut self,
        folder_id: &str,
        new_name: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.controller.rename_folder(folder_id, new_name)
    }

    /// Explicitly sets a Sidebar folder's collapsed flag, returning `Ok(true)` when it changed.
    pub fn set_folder_collapsed(
        &mut self,
        folder_id: &str,
        collapsed: bool,
    ) -> Result<bool, CoreError> {
        self.controller.set_folder_collapsed(folder_id, collapsed)
    }

    /// Toggles a Sidebar folder's collapsed state and returns the updated `collapsed` value.
    pub fn toggle_folder_collapsed(&mut self, folder_id: &str) -> Result<bool, CoreError> {
        self.controller.toggle_folder_collapsed(folder_id)
    }

    /// Assigns `session_id` to `folder_id` (`Some`) or moves it back to root (`None`).
    pub fn set_session_folder(
        &mut self,
        session_id: SessionId,
        folder_id: Option<&str>,
    ) -> Result<bool, CoreError> {
        self.controller.set_session_folder(session_id, folder_id)
    }

    /// Groups `target_id` and `dragged_id` into a newly created expanded folder in order.
    pub fn group_sessions_into_folder(
        &mut self,
        dragged_id: SessionId,
        target_id: SessionId,
        default_name: impl Into<String>,
    ) -> Result<crate::domain::SessionFolder, CoreError> {
        self.controller
            .group_sessions_into_folder(dragged_id, target_id, default_name)
    }

    /// Deletes a Sidebar folder and moves its member Sessions back to root without closing them.
    pub fn delete_folder(&mut self, folder_id: &str) -> Result<usize, CoreError> {
        self.controller.delete_folder(folder_id)
    }

    /// Removes any Sidebar folder with zero assigned Sessions, returning the number removed.
    pub fn prune_empty_folders(&mut self) -> usize {
        self.controller.prune_empty_folders()
    }

    /// Moves `folder_id` to `target_index` (clamped to the last valid folder slot) in Sidebar display order.
    pub fn reorder_folder(
        &mut self,
        folder_id: &str,
        target_index: usize,
    ) -> Result<bool, CoreError> {
        self.controller.reorder_folder(folder_id, target_index)
    }

    /// Focuses the given Session and emits DECSET 1004 focus transitions where enabled.
    pub fn focus_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        self.controller.focus_session(session_id)?;
        self.reconcile_all_focus_deferred();
        Ok(())
    }

    /// Renames a Session via an explicit user-initiated action, pinning the title against auto-renames;
    /// a blank title keeps the current title and returns the Session to terminal auto-naming.
    pub fn rename_session(
        &mut self,
        session_id: SessionId,
        title: String,
    ) -> Result<(), CoreError> {
        if title.trim().is_empty() {
            self.controller.set_session_user_named(session_id, false)?;
            self.last_terminal_normalized_title.remove(&session_id);
            if let Some(pane_title) = self.session_backend.session_pane_title(session_id) {
                self.sync_session_title_from_terminal(session_id, &pane_title, true)?;
            }
            return Ok(());
        }
        self.controller.set_session_title(session_id, title)?;
        if let Some(pane_title) = self.session_backend.session_pane_title(session_id)
            && self
                .last_synced_pane_titles
                .get(&session_id)
                .map(String::as_str)
                != Some(pane_title.as_str())
        {
            self.seed_terminal_title_baseline(session_id, &pane_title);
        }
        Ok(())
    }

    /// Sets whether `session_id` is pinned by an explicit user-chosen title (`user_named = true`) or open to auto-naming (`false`).
    pub fn set_session_user_named(
        &mut self,
        session_id: SessionId,
        user_named: bool,
    ) -> Result<(), CoreError> {
        self.controller
            .set_session_user_named(session_id, user_named)
    }

    /// Recovers a persisted non-`user_named` Session title that was previously clobbered to a bare hostname
    /// using the Session's or persisted `working_directory` basename, or `"shell"` when no usable CWD exists.
    pub fn recover_clobbered_persisted_session_title(
        &mut self,
        session_id: SessionId,
        persisted_title: &str,
        persisted_working_directory: Option<&str>,
    ) -> Result<bool, CoreError> {
        let Some(session) = self.controller.session(session_id) else {
            return Ok(false);
        };
        if session.user_named
            || session.is_external_app()
            || session.is_webview()
            || session.is_helper
        {
            return Ok(false);
        }
        let host = self
            .controller
            .hosts()
            .iter()
            .find(|candidate| candidate.id == session.host_id);
        let current_is_bare = is_bare_hostname_title(&session.title, host);
        let persisted_is_bare = is_bare_hostname_title(persisted_title, host);
        if !current_is_bare
            && (!persisted_is_bare || !is_generic_placeholder_title(&session.title, host))
        {
            return Ok(false);
        }
        let recovered = session
            .working_directory
            .as_deref()
            .and_then(auto_session_title_from_working_directory)
            .or_else(|| {
                persisted_working_directory.and_then(auto_session_title_from_working_directory)
            });
        if let Some(dir_name) = recovered {
            return self
                .controller
                .apply_auto_session_title(session_id, dir_name);
        }
        if current_is_bare {
            return self
                .controller
                .apply_auto_session_title(session_id, "shell".to_string());
        }
        Ok(false)
    }

    /// Seeds the last normalized terminal title baseline for `session_id` without changing its current Sidebar title.
    ///
    /// Keeps persisted titles intact across unchanged `tmux #{pane_title}` polls and spinner ticks
    /// while still allowing Signal 2 agent detection and later terminal title changes on unnamed Sessions.
    pub fn seed_terminal_title_baseline(&mut self, session_id: SessionId, raw_title: &str) {
        if self.controller.session(session_id).is_some()
            && let Some(normalized) = normalize_terminal_session_title(raw_title)
        {
            self.last_terminal_normalized_title
                .insert(session_id, normalized);
        }
    }

    /// Focuses a Session by 1-based shortcut number (`Cmd+1..9`).
    pub fn focus_session_by_number(
        &mut self,
        one_based_index: usize,
    ) -> Result<SessionId, CoreError> {
        let target_id = self.controller.focus_session_by_number(one_based_index)?;
        self.reconcile_all_focus_deferred();
        Ok(target_id)
    }

    /// Advances focus to the next Session (`Cmd+Option+Down`).
    pub fn focus_next_session(&mut self) -> Option<SessionId> {
        let target_id = self.controller.focus_next_session()?;
        self.reconcile_all_focus_deferred();
        Some(target_id)
    }

    /// Moves focus to the previous Session (`Cmd+Option+Up`).
    pub fn focus_previous_session(&mut self) -> Option<SessionId> {
        let target_id = self.controller.focus_previous_session()?;
        self.reconcile_all_focus_deferred();
        Some(target_id)
    }

    /// Cycles focus to the next Session needing attention (`Cmd+Shift+U`).
    pub fn focus_next_attention_session(&mut self) -> Option<SessionId> {
        let target_id = self.controller.focus_next_attention_session()?;
        self.reconcile_all_focus_deferred();
        Some(target_id)
    }

    /// Updates whether the top-level OwO Mux window is active, dispatching DECSET 1004 events.
    pub fn set_window_focused(&mut self, focused: bool) -> Result<(), CoreError> {
        if self.window_focused == focused {
            return Ok(());
        }
        self.window_focused = focused;
        self.reconcile_all_focus().map(|_| ())
    }

    /// Toggles visibility of a modular Panel slot.
    pub fn toggle_panel(&mut self, slot: PanelSlot) -> Result<bool, CoreError> {
        self.controller.toggle_panel(slot)
    }

    /// Explicitly sets visibility of a modular Panel slot.
    pub fn set_panel_visible(&mut self, slot: PanelSlot, visible: bool) -> Result<bool, CoreError> {
        self.controller.set_panel_visible(slot, visible)
    }

    /// Opens the unified right drawer on `tab`, hiding the sibling right-drawer tab.
    pub fn select_right_drawer_tab(&mut self, tab: RightDrawerTab) -> Result<(), CoreError> {
        self.controller.select_right_drawer_tab(tab)
    }

    /// Collapses the unified right drawer if open, or reopens it on the last active tab (`Cmd+B`).
    pub fn toggle_right_drawer(&mut self) -> Result<Option<RightDrawerTab>, CoreError> {
        self.controller.toggle_right_drawer()
    }

    /// Resets `last_right_drawer_tab` back to `Tickets` when it points at a disabled `Transcripts` tab.
    pub fn reset_last_right_drawer_tab_if_transcripts(&mut self) {
        self.controller.reset_last_right_drawer_tab_if_transcripts();
    }

    /// Synchronizes open Tickets into controller state while preserving Session bindings.
    pub fn sync_tickets(&mut self, tickets: Vec<Ticket>) {
        self.controller.sync_tickets(tickets);
    }

    /// Binds a live Session, a Ticket, and the Session's Buddy note.
    pub fn link_session_to_ticket(
        &mut self,
        session_id: SessionId,
        ticket_id: TicketId,
        buddy_note: Option<String>,
    ) -> Result<(), CoreError> {
        self.controller
            .link_session_to_ticket(session_id, ticket_id, buddy_note)
    }

    /// Focuses the Session linked to `ticket_id`.
    pub fn focus_ticket_session(&mut self, ticket_id: &TicketId) -> Result<SessionId, CoreError> {
        let target_id = self.controller.focus_ticket_session(ticket_id)?;
        self.reconcile_all_focus_deferred();
        Ok(target_id)
    }

    /// Encodes a keyboard press for the active Session and writes the VT bytes to its PTY.
    pub fn send_key_to_active(&mut self, input: &TerminalKeyInput) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        Ok(self.send_key_to_session(active_id, input)? > 0)
    }

    /// Encodes a keyboard press for `session_id` (respecting DECCKM application cursor mode, Kitty Keyboard Protocol, and primary-screen Cmd line edits) and writes it to its PTY.
    /// A webview Session writes nothing and returns 0: its WKWebView takes its own keystrokes.
    pub fn send_key_to_session(
        &mut self,
        session_id: SessionId,
        input: &TerminalKeyInput,
    ) -> Result<usize, CoreError> {
        self.send_key_event_to_session(session_id, &TerminalKeyEvent::from_input(input.clone()))
    }

    /// Encodes a keyboard event for `session_id` by delegating to `TerminalBackend::encode_key_event`
    /// while preserving primary-screen `Cmd+Left/Right/Backspace/Delete` readline shortcuts.
    /// A webview Session writes nothing and returns 0: its WKWebView takes its own keystrokes.
    pub fn send_key_event_to_session(
        &mut self,
        session_id: SessionId,
        event: &TerminalKeyEvent,
    ) -> Result<usize, CoreError> {
        match self.controller.session(session_id) {
            None => return Err(CoreError::UnknownSession(session_id)),
            Some(session) if session.is_webview() => return Ok(0),
            Some(_) => {}
        }
        let is_release = event.action == TerminalKeyAction::Release;
        let option_as_alt = self.option_as_alt;
        let allow_primary_cmd = !event.composing && !is_release;
        let encoded = match self.terminals.get_mut(&session_id) {
            Some(terminal) => {
                let active_screen_is_alternate = terminal.active_screen_is_alternate()?;
                match terminal.encode_key_event(event, option_as_alt)? {
                    Some(bytes) => Some(bytes),
                    None if allow_primary_cmd => {
                        encode_primary_screen_cmd_shortcut(&event.input, active_screen_is_alternate)
                    }
                    None => None,
                }
            }
            None => encode_key_event_with_options(event, false, option_as_alt, 0).or_else(|| {
                allow_primary_cmd
                    .then(|| encode_primary_screen_cmd_shortcut(&event.input, false))
                    .flatten()
            }),
        };
        let Some(bytes) = encoded else {
            return Ok(0);
        };
        if is_release {
            self.session_backend.write_input(session_id, &bytes)?;
        } else {
            self.write_user_input(session_id, &bytes)?;
        }
        Ok(bytes.len())
    }

    /// Encodes clipboard text for the active Session (respecting bracketed paste) and writes it to its PTY.
    pub fn send_paste_to_active(&mut self, text: &str) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        self.send_paste_to_session(active_id, text)?;
        Ok(true)
    }

    /// Encodes pasted text for `session_id` via `TerminalBackend::encode_paste` and writes it to its PTY.
    /// A webview Session writes nothing and returns 0: its WKWebView takes its own keystrokes.
    pub fn send_paste_to_session(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<usize, CoreError> {
        match self.controller.session(session_id) {
            None => return Err(CoreError::UnknownSession(session_id)),
            Some(session) if session.is_webview() => return Ok(0),
            Some(_) => {}
        }
        let bytes = match self.terminals.get(&session_id) {
            Some(terminal) => terminal.encode_paste(text)?,
            None => encode_paste_bytes(text, false),
        };
        self.write_user_input(session_id, &bytes)?;
        Ok(bytes.len())
    }

    /// Writes raw keystroke bytes to `session_id`, snapping scrollback and updating state detection.
    pub fn send_raw_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        if self.controller.session(session_id).is_none() {
            return Err(CoreError::UnknownSession(session_id));
        }
        self.write_user_input(session_id, bytes)
    }

    /// Scrolls the active Session's terminal viewport.
    pub fn scroll_active_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(());
        };
        self.scroll_session_viewport(active_id, scroll)
    }

    /// Scrolls `session_id`'s terminal viewport.
    pub fn scroll_session_viewport(
        &mut self,
        session_id: SessionId,
        scroll: TerminalScroll,
    ) -> Result<(), CoreError> {
        if let Some(terminal) = self.terminals.get_mut(&session_id) {
            terminal.scroll_viewport(scroll)?;
            let scrolled_toward_bottom = matches!(scroll, TerminalScroll::Bottom)
                || matches!(scroll, TerminalScroll::Delta(delta) if delta > 0);
            if scrolled_toward_bottom {
                self.telemetry_dirty_sessions.insert(session_id);
            }
        }
        Ok(())
    }

    /// Returns whether `session_id`'s terminal currently has any DECSET mouse tracking mode enabled.
    pub fn session_mouse_tracking_enabled(&self, session_id: SessionId) -> Result<bool, CoreError> {
        match self.terminals.get(&session_id) {
            Some(terminal) => terminal.mouse_tracking_enabled(),
            None => Ok(false),
        }
    }

    /// Returns whether the active Session's terminal currently has any DECSET mouse tracking mode enabled.
    pub fn active_mouse_tracking_enabled(&self) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        self.session_mouse_tracking_enabled(active_id)
    }

    /// Returns whether the active Session's terminal currently has `DECSET 1007` (`ALT_SCROLL`) enabled.
    pub fn active_alt_scroll_enabled(&self) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        match self.terminals.get(&active_id) {
            Some(terminal) => terminal.alt_scroll_enabled(),
            None => Ok(false),
        }
    }

    /// Returns whether the active Session's terminal is currently on the alternate screen buffer.
    pub fn active_screen_is_alternate(&self) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        match self.terminals.get(&active_id) {
            Some(terminal) => terminal.active_screen_is_alternate(),
            None => Ok(false),
        }
    }

    /// Encodes a mouse event for the active Session and writes any resulting VT bytes to its PTY.
    ///
    /// Returns `Ok(true)` when non-empty mouse report bytes were written.
    pub fn send_mouse_event_to_active(
        &mut self,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
    ) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let bytes = match self.terminals.get_mut(&active_id) {
            Some(terminal) => terminal.encode_mouse_event(event, surface)?,
            None => return Ok(false),
        };
        if bytes.is_empty() {
            return Ok(false);
        }
        self.session_backend.write_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Encodes `steps` mouse scroll-wheel notches into a single batched PTY write for `session_id`.
    ///
    /// Coalescing repeated wheel reports avoids saturating bounded remote tmux worker queues.
    pub fn send_mouse_wheel_to_session(
        &mut self,
        session_id: SessionId,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
        steps: usize,
    ) -> Result<bool, CoreError> {
        if steps == 0 {
            return Ok(false);
        }
        let single = match self.terminals.get_mut(&session_id) {
            Some(terminal) => terminal.encode_mouse_event(event, surface)?,
            None => return Ok(false),
        };
        if single.is_empty() {
            return Ok(false);
        }
        let batched = single.repeat(steps);
        self.session_backend.write_input(session_id, &batched)?;
        Ok(true)
    }

    /// Encodes `steps` mouse scroll-wheel notches into a single batched PTY write for the active Session.
    ///
    /// Coalescing repeated wheel reports avoids saturating bounded remote tmux worker queues.
    pub fn send_mouse_wheel_to_active(
        &mut self,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
        steps: usize,
    ) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        self.send_mouse_wheel_to_session(active_id, event, surface, steps)
    }

    /// Translates vertical scroll wheel lines into `DECSET 1007` (`ALT_SCROLL`) Up/Down arrows on `session_id`'s alternate screen.
    ///
    /// Returns `Ok(true)` when `ALT_SCROLL` handled the scroll and wrote arrow bytes to `session_id`'s PTY.
    pub fn send_alt_scroll_to_session(
        &mut self,
        session_id: SessionId,
        delta_lines: isize,
    ) -> Result<bool, CoreError> {
        let Some(terminal) = self.terminals.get(&session_id) else {
            return Ok(false);
        };
        if terminal.mouse_tracking_enabled()?
            || !terminal.active_screen_is_alternate()?
            || !terminal.alt_scroll_enabled()?
        {
            return Ok(false);
        }
        let app_cursor = terminal.application_cursor_keys_enabled()?;
        let bytes = encode_alt_scroll_bytes(delta_lines, app_cursor);
        if bytes.is_empty() {
            return Ok(false);
        }
        self.session_backend.write_input(session_id, &bytes)?;
        Ok(true)
    }

    /// Translates vertical scroll wheel lines into `DECSET 1007` (`ALT_SCROLL`) Up/Down arrows on the active alternate screen.
    ///
    /// Returns `Ok(true)` when `ALT_SCROLL` handled the scroll and wrote arrow bytes to the active PTY.
    pub fn send_alt_scroll_to_active(&mut self, delta_lines: isize) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        self.send_alt_scroll_to_session(active_id, delta_lines)
    }

    /// Synthesizes deterministic horizontal cursor-movement arrows for a click inside the active Session's shell prompt.
    pub fn click_to_position_active_cursor(
        &mut self,
        target: TerminalCellPoint,
        snapshot: &TerminalSnapshot,
        trigger: ClickCursorTrigger,
    ) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let Some(terminal) = self.terminals.get(&active_id) else {
            return Ok(false);
        };
        let shell_state = PromptShellState {
            shell_integration_active: self.shell_integration_sessions.contains(&active_id),
            cursor_at_prompt: terminal.cursor_at_prompt()?,
        };
        let context = build_click_cursor_context(terminal)?;
        let Some(bytes) =
            plan_shell_click_cursor_bytes(snapshot, target, trigger, context, shell_state)
        else {
            return Ok(false);
        };
        if bytes.is_empty() {
            return Ok(false);
        }
        self.session_backend.write_input(active_id, &bytes)?;
        Ok(true)
    }

    /// Updates viewport dimensions across every active terminal engine and live PTY backend.
    pub fn resize_viewport(&mut self, new_size: TerminalSize) -> Result<(), CoreError> {
        if self.viewport_size == new_size {
            return Ok(());
        }

        let active_session_id = self.controller.active_session_id();
        let session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .filter(|session| !session.is_helper || active_session_id == Some(session.id))
            .map(|session| session.id)
            .collect();

        let mut first_error: Option<CoreError> = None;
        for session_id in session_ids {
            if let Err(err) = self.resize_session(session_id, new_size)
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

    /// Resizes a single Session's terminal engine and live PTY backend to `new_size`.
    pub fn resize_session(
        &mut self,
        session_id: SessionId,
        new_size: TerminalSize,
    ) -> Result<(), CoreError> {
        let mut first_error: Option<CoreError> = None;
        if let Some(terminal) = self.terminals.get_mut(&session_id)
            && let Err(err) = terminal.resize(new_size)
            && first_error.is_none()
        {
            first_error = Some(err);
        }
        let is_exited = self
            .detectors
            .get(&session_id)
            .is_some_and(SessionStateDetector::is_exited);
        if !is_exited {
            if let Some(detector) = self.detectors.get_mut(&session_id) {
                detector.on_terminal_redraw(self.last_timestamp_ms);
            }
            if let Err(err) = self.session_backend.resize_session(session_id, new_size)
                && !matches!(err, CoreError::UnknownSession(_))
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }
        self.pty_stream_hub.publish_resize(session_id, new_size);
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Cancels pending prompt edits, refreshes backend metadata/poll throttles, and forces a clean hard redraw
    /// of the active non-exited Session at the current viewport dimensions.
    ///
    /// Returns `Ok(true)` when a redraw was dispatched to the active live Session, or `Ok(false)` when no
    /// live active Session exists.
    pub fn hard_redraw_active_session(&mut self) -> Result<bool, CoreError> {
        self.last_liveness_poll_ms = None;
        self.last_working_directory_poll_ms = None;
        self.last_telemetry_poll_ms = None;
        self.session_backend.refresh_metadata();

        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        let is_exited = self
            .detectors
            .get(&active_id)
            .is_some_and(SessionStateDetector::is_exited);
        if is_exited {
            return Ok(false);
        }
        if let Some(detector) = self.detectors.get_mut(&active_id) {
            detector.on_terminal_redraw(self.last_timestamp_ms);
        }
        self.session_backend
            .force_redraw_session(active_id, self.viewport_size)?;
        Ok(true)
    }

    /// Forces an immediate full tracking refresh across every live Session (active and unfocused) at the current monotonic timestamp.
    ///
    /// Bypasses `LIVENESS_POLL_INTERVAL_MS`, `WORKING_DIRECTORY_POLL_INTERVAL_MS`, `TELEMETRY_POLL_INTERVAL_MS`,
    /// and dirty flags to reconcile OS liveness, working directories, Layer 2 footer telemetry (`context_used_percent`,
    /// `active_subagents`), 4-way viewport activity (`ActiveWork`, `InteractivePrompt`, `ErrorPrompt`, `IdlePrompt`),
    /// Signal 3 agent detection, and detector timers (`on_tick`) across all non-exited Sessions.
    /// Returns `Ok(true)` when any Session status, telemetry, detected agent, title, or working directory changed.
    pub fn force_refresh_all_session_tracking(&mut self) -> Result<bool, CoreError> {
        let now_ms = self.last_timestamp_ms;
        self.poll_liveness_and_timers_inner(now_ms, true)
    }

    /// Advances the runtime's monotonic timestamp without draining events so user input sees current time.
    pub fn set_timestamp_ms(&mut self, now_ms: u64) {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
    }

    /// Drains pending Session events using the last recorded monotonic timestamp.
    pub fn pump_events(&mut self) -> Result<bool, CoreError> {
        self.pump_events_at(self.last_timestamp_ms)
    }

    /// Drains pending Session output/exit/error events and advances liveness & debounce timers at `now_ms`.
    ///
    /// Coalesces consecutive `Output` chunks per Session, reconciles focus once per modified Session
    /// per tick, and processes the entire polled batch so one Session's error never drops siblings.
    pub fn pump_events_at(&mut self, now_ms: u64) -> Result<bool, CoreError> {
        self.pump_events_detailed_at(now_ms)
            .map(PumpOutcome::any_event_or_change)
    }

    /// Drains pending Session events at `now_ms`, separating active-terminal dirtying from chrome/background updates.
    ///
    /// Noisy background Sessions that remain in the same status leave `active_terminal_dirty == false` and
    /// `chrome_dirty == false`, avoiding redundant active-terminal snapshots and GPUI repaints.
    pub fn pump_events_detailed_at(&mut self, now_ms: u64) -> Result<PumpOutcome, CoreError> {
        let now_ms = self.last_timestamp_ms.max(now_ms);
        self.last_timestamp_ms = now_ms;

        let mut first_error: Option<CoreError> = self.deferred_errors.drain(..).next();
        let active_session_id = self.controller.active_session_id();
        let helper_session_id = self.controller.helper_session_id();
        let prioritized_helper = self.helper_prioritized.then_some(helper_session_id).flatten();
        let events = self
            .session_backend
            .poll_events_prioritized_with_secondary(active_session_id, prioritized_helper);
        let mut outcome = PumpOutcome::default();
        let mut modified_sessions: Vec<SessionId> = Vec::new();
        let mut pending_output: Option<(SessionId, Vec<u8>)> = None;

        for event in events {
            match event {
                SessionOutputEvent::Output { session_id, bytes } => {
                    if !bytes.is_empty() {
                        self.pty_stream_hub.publish_output(session_id, &bytes);
                        if active_session_id == Some(session_id) {
                            outcome.active_terminal_dirty = true;
                        } else {
                            outcome.background_output = true;
                        }
                        if helper_session_id == Some(session_id) {
                            outcome.helper_terminal_dirty = true;
                        }
                    }
                    match &mut pending_output {
                        Some((pending_id, buffer)) if *pending_id == session_id => {
                            buffer.extend_from_slice(&bytes);
                        }
                        Some(_) => {
                            let flushed = pending_output.replace((session_id, bytes));
                            self.flush_pending_output(
                                flushed,
                                &mut modified_sessions,
                                now_ms,
                                &mut outcome,
                                &mut first_error,
                            );
                        }
                        None => {
                            pending_output = Some((session_id, bytes));
                        }
                    }
                }
                SessionOutputEvent::Exited {
                    session_id,
                    exit_code,
                } => {
                    let flushed = pending_output.take();
                    self.flush_pending_output(
                        flushed,
                        &mut modified_sessions,
                        now_ms,
                        &mut outcome,
                        &mut first_error,
                    );
                    if active_session_id == Some(session_id) {
                        outcome.active_terminal_dirty = true;
                    }
                    if helper_session_id == Some(session_id) {
                        outcome.helper_terminal_dirty = true;
                    }
                    if self.flush_session_artifact_scanner(session_id) {
                        outcome.chrome_dirty = true;
                    }
                    self.artifact_dirty_sessions.remove(&session_id);
                    let status = match self.detectors.get_mut(&session_id) {
                        Some(detector) => detector.on_process_exit(exit_code),
                        None => status_for_exit_code(exit_code),
                    };
                    self.reported_focus.remove(&session_id);
                    self.idle_shell_sessions.remove(&session_id);
                    self.last_foreground_job_active.remove(&session_id);
                    self.agent_enter_grace_until_ms.remove(&session_id);
                    let telemetry_result = self.clear_session_telemetry(session_id, now_ms);
                    let agent_result = self.reset_session_detected_agent(session_id);
                    let pty_exited_result =
                        match self.controller.mark_session_pty_exited(session_id) {
                            Ok(changed) => Ok(changed),
                            Err(CoreError::UnknownSession(_)) => Ok(false),
                            Err(err) => Err(err),
                        };
                    let status_result = self.sync_session_status(session_id, status);
                    if status == SessionStatus::Error {
                        let has_existing_message = self
                            .controller
                            .session(session_id)
                            .and_then(|session| session.error_message.as_ref())
                            .is_some();
                        if !has_existing_message {
                            let reason = match exit_code {
                                Some(code) => format!("Process exited with code {code}"),
                                None => "Process exited with an error".to_string(),
                            };
                            let _ = ignore_unknown_session(
                                self.controller
                                    .set_session_error_message(session_id, Some(reason)),
                            );
                        }
                    }
                    if matches!(telemetry_result, Ok(true))
                        || matches!(agent_result, Ok(true))
                        || matches!(pty_exited_result, Ok(true))
                        || matches!(status_result, Ok(true))
                    {
                        outcome.chrome_dirty = true;
                    }
                    if let Err(err) = telemetry_result
                        .map(|_| ())
                        .and(agent_result.map(|_| ()))
                        .and(pty_exited_result.map(|_| ()))
                        .and(status_result.map(|_| ()))
                        && first_error.is_none()
                    {
                        first_error = Some(err);
                    }
                }
                SessionOutputEvent::Error {
                    session_id,
                    message,
                } => {
                    let flushed = pending_output.take();
                    self.flush_pending_output(
                        flushed,
                        &mut modified_sessions,
                        now_ms,
                        &mut outcome,
                        &mut first_error,
                    );
                    if active_session_id == Some(session_id) {
                        outcome.active_terminal_dirty = true;
                    }
                    if helper_session_id == Some(session_id) {
                        outcome.helper_terminal_dirty = true;
                    }
                    outcome.chrome_dirty = true;
                    let _ = self.flush_session_artifact_scanner(session_id);
                    self.artifact_dirty_sessions.remove(&session_id);
                    let status = match self.detectors.get_mut(&session_id) {
                        Some(detector) => detector.on_backend_error(),
                        None => SessionStatus::Error,
                    };
                    self.idle_shell_sessions.remove(&session_id);
                    self.agent_enter_grace_until_ms.remove(&session_id);
                    let _ = self.clear_session_telemetry(session_id, now_ms);
                    let _ = self.reset_session_detected_agent(session_id);
                    let _ = self.sync_session_status(session_id, status);
                    if status == SessionStatus::Error {
                        let _ = ignore_unknown_session(
                            self.controller
                                .set_session_error_message(session_id, Some(message.clone())),
                        );
                    }
                    let host_id = self
                        .controller
                        .session(session_id)
                        .map(|session| session.host_id.as_str());
                    crate::file_logger::log_session_error(
                        "SessionOutputEvent::Error",
                        Some(session_id),
                        host_id,
                        &message,
                    );
                    if first_error.is_none() {
                        first_error =
                            Some(CoreError::backend(format!("session {session_id}"), message));
                    }
                }
            }
        }

        self.flush_pending_output(
            pending_output.take(),
            &mut modified_sessions,
            now_ms,
            &mut outcome,
            &mut first_error,
        );

        for session_id in modified_sessions {
            match self.reconcile_session_focus(session_id) {
                Ok(updated) => outcome.chrome_dirty |= updated,
                Err(err) if first_error.is_none() => first_error = Some(err),
                Err(_) => {}
            }
        }

        match self.poll_liveness_and_timers(now_ms) {
            Ok(timer_changed) => outcome.chrome_dirty |= timer_changed,
            Err(err) if first_error.is_none() => first_error = Some(err),
            Err(_) => {}
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(outcome),
        }
    }

    /// Flushes a coalesced per-Session output batch into its terminal engine and records its modification.
    fn flush_pending_output(
        &mut self,
        pending: Option<(SessionId, Vec<u8>)>,
        modified_sessions: &mut Vec<SessionId>,
        now_ms: u64,
        outcome: &mut PumpOutcome,
        first_error: &mut Option<CoreError>,
    ) {
        if let Some((session_id, bytes)) = pending {
            if !bytes.is_empty() {
                record_modified_session(modified_sessions, session_id);
            }
            match self.apply_session_output(session_id, &bytes, now_ms) {
                Ok((chrome_changed, vt_parse_us)) => {
                    outcome.chrome_dirty |= chrome_changed;
                    if self.controller.debug_mode() && !bytes.is_empty() {
                        outcome.pty_bytes_processed =
                            outcome.pty_bytes_processed.saturating_add(bytes.len());
                        outcome.last_vt_parse_us = vt_parse_us;
                    }
                }
                Err(err) if first_error.is_none() => *first_error = Some(err),
                Err(_) => {}
            }
        }
    }

    /// Returns `true` when `session_id` still needs a Layer 2 footer scan for telemetry, Signal 3 agent hints, or 4-way viewport activity classification (`RULE-027`).
    fn needs_footer_scan(&self, session_id: SessionId) -> bool {
        let osc_complete = self.osc_telemetry.get(&session_id).is_some_and(|osc| {
            osc.context_used_percent.is_some() && osc.active_subagents.is_some()
        });
        let agent_known = self
            .agent_detectors
            .get(&session_id)
            .is_some_and(SessionAgentDetector::has_detected_agent);
        let needs_viewport_activity = self
            .detectors
            .get(&session_id)
            .is_some_and(|detector| !detector.is_layer1_status_owned());
        !(osc_complete && agent_known && !needs_viewport_activity)
    }

    /// Returns `true` when at least one dirty Session is actually eligible for a Layer 2 footer telemetry scan.
    fn has_actionable_telemetry_dirty(&self) -> bool {
        self.telemetry_dirty_sessions.iter().any(|session_id| {
            !self.idle_shell_sessions.contains(session_id)
                && !self
                    .detectors
                    .get(session_id)
                    .is_some_and(SessionStateDetector::is_exited)
                && self.needs_footer_scan(*session_id)
                && self
                    .terminals
                    .get(session_id)
                    .is_some_and(|terminal| matches!(terminal.is_viewport_at_bottom(), Ok(true)))
        })
    }

    /// Returns `true` when the active visible Session is dirty and eligible for a focused Layer 2 wrapped-artifact scan.
    fn has_actionable_artifact_dirty(&self) -> bool {
        if !self.window_focused {
            return false;
        }
        let Some(active_id) = self.controller.active_session_id() else {
            return false;
        };
        self.artifact_dirty_sessions.contains(&active_id)
            && !self
                .detectors
                .get(&active_id)
                .is_some_and(SessionStateDetector::is_exited)
            && self.terminals.contains_key(&active_id)
    }

    /// Returns `true` when the active visible Session has a Layer 2 wrapped-artifact viewport scan due at `now_ms`.
    ///
    /// Allows `CockpitShell` to release its cached `Arc<TerminalSnapshot>` right before the scan so
    /// `GhosttyTerminalBackend::snapshot_shared` mutates in place (`Arc::make_mut`, `strong_count == 1`) with zero grid clone (`#67`).
    pub fn is_active_artifact_viewport_scan_due(&self, now_ms: u64) -> bool {
        self.has_actionable_artifact_dirty()
            && self
                .last_artifact_scan_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= TELEMETRY_POLL_INTERVAL_MS)
    }

    /// Returns the earliest monotonic millisecond timestamp when any silence-debounce, dirty footer telemetry,
    /// active wrapped-artifact, pending cursor-move, or pending selection-delete timer becomes due.
    pub fn next_timer_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        let mut earliest: Option<u64> = None;

        for detector in self.detectors.values() {
            if let Some(deadline) = detector.next_tick_deadline_ms() {
                earliest = Some(match earliest {
                    Some(current) => current.min(deadline),
                    None => deadline,
                });
            }
        }

        if self.has_actionable_telemetry_dirty() {
            let telemetry_deadline = self.last_telemetry_poll_ms.map_or(now_ms, |last| {
                last.saturating_add(TELEMETRY_POLL_INTERVAL_MS)
            });
            earliest = Some(match earliest {
                Some(current) => current.min(telemetry_deadline),
                None => telemetry_deadline,
            });
        }

        if self.has_actionable_artifact_dirty() {
            let artifact_deadline = self.last_artifact_scan_ms.map_or(now_ms, |last| {
                last.saturating_add(TELEMETRY_POLL_INTERVAL_MS)
            });
            earliest = Some(match earliest {
                Some(current) => current.min(artifact_deadline),
                None => artifact_deadline,
            });
        }

        earliest
    }

    /// Immediately probes the active Session's OS/transport working directory without waiting for the poll interval.
    ///
    /// Forces synchronization with the live backend directory even if an earlier OSC 7 sequence diverged.
    /// Returns `Ok(true)` if the active Session's tracked `working_directory` changed.
    pub fn refresh_active_session_working_directory(&mut self) -> Result<bool, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(false);
        };
        if self
            .detectors
            .get(&active_id)
            .is_some_and(SessionStateDetector::is_exited)
        {
            return Ok(false);
        }
        self.poll_session_working_directory(active_id, true)
    }

    /// Captures a renderable snapshot for the currently focused Session, if any.
    pub fn active_snapshot(&mut self) -> Result<Option<TerminalSnapshot>, CoreError> {
        match self.active_terminal_mut() {
            Some(terminal) => terminal.snapshot().map(Some),
            None => Ok(None),
        }
    }

    /// Captures a shared immutable `Arc<TerminalSnapshot>` for the currently focused Session, if any.
    pub fn active_snapshot_shared(&mut self) -> Result<Option<Arc<TerminalSnapshot>>, CoreError> {
        match self.active_terminal_mut() {
            Some(terminal) => terminal.snapshot_shared().map(Some),
            None => Ok(None),
        }
    }

    /// Captures a shared `Arc<TerminalSnapshot>` for `session_id`, if its terminal backend exists.
    pub fn snapshot_session_shared(
        &mut self,
        session_id: SessionId,
    ) -> Result<Option<Arc<TerminalSnapshot>>, CoreError> {
        match self.terminals.get_mut(&session_id) {
            Some(terminal) => terminal.snapshot_shared().map(Some),
            None => Ok(None),
        }
    }

    /// Extracts trimmed visible text from the active Session's terminal viewport.
    pub fn active_visible_text(&mut self) -> Result<Option<String>, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(None);
        };
        self.session_visible_text(active_id).map(Some)
    }

    /// Returns the native OSC 8 hyperlink URI attached to viewport cell `(col, row)` in the active Session, if any.
    pub fn active_hyperlink_at(&self, col: u16, row: u16) -> Result<Option<String>, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(None);
        };
        match self.terminals.get(&active_id) {
            Some(terminal) => terminal.hyperlink_at(col, row),
            None => Ok(None),
        }
    }

    /// Formats plain text between absolute scrollback points in the active Session, or `None` when unsupported or evicted.
    pub fn active_scrollback_text(
        &mut self,
        start: TerminalScrollbackPoint,
        end: TerminalScrollbackPoint,
    ) -> Result<Option<String>, CoreError> {
        match self.active_terminal_mut() {
            Some(terminal) => terminal.scrollback_text(start, end),
            None => Ok(None),
        }
    }

    /// Returns the OSC 133 command output block at viewport `row` (or latest marked output when `None`) in the active Session, if any.
    pub fn active_output_block_at(&self, row: Option<u16>) -> Result<Option<String>, CoreError> {
        let Some(active_id) = self.controller.active_session_id() else {
            return Ok(None);
        };
        match self.terminals.get(&active_id) {
            Some(terminal) => terminal.output_block_at(row),
            None => Ok(None),
        }
    }

    /// Extracts trimmed visible text from `session_id`'s terminal viewport.
    pub fn session_visible_text(&mut self, session_id: SessionId) -> Result<String, CoreError> {
        if self.controller.session(session_id).is_none() {
            return Err(CoreError::UnknownSession(session_id));
        }
        match self.terminals.get_mut(&session_id) {
            Some(terminal) => terminal.visible_text(),
            None => Err(CoreError::UnknownSession(session_id)),
        }
    }

    /// Extracts bounded recent plain-text lines (scrollback + viewport) for `session_id`.
    pub fn session_recent_text_lines(
        &mut self,
        session_id: SessionId,
        max_lines: usize,
    ) -> Result<Vec<String>, CoreError> {
        if self.controller.session(session_id).is_none() {
            return Err(CoreError::UnknownSession(session_id));
        }
        match self.terminals.get_mut(&session_id) {
            Some(terminal) => terminal.recent_text_lines(max_lines),
            None => Err(CoreError::UnknownSession(session_id)),
        }
    }

    /// Captures bounded recent plain-text lines (scrollback + viewport) for every open Session in Sidebar order.
    ///
    /// Isolates per-Session terminal backend failures into `deferred_errors` so one degraded Session never
    /// prevents the Command Palette from indexing all other open Sessions (`RULE-025`).
    pub fn snapshot_all_session_recent_lines(
        &mut self,
        max_raw_lines_per_session: usize,
    ) -> Vec<(SessionId, Vec<String>)> {
        if max_raw_lines_per_session == 0 {
            return Vec::new();
        }
        let session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect();
        let mut results = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            let Some(terminal) = self.terminals.get_mut(&session_id) else {
                continue;
            };
            match terminal.recent_text_lines(max_raw_lines_per_session) {
                Ok(lines) => results.push((session_id, lines)),
                Err(err) => {
                    self.deferred_errors.push(err);
                    results.push((session_id, Vec::new()));
                }
            }
        }
        results
    }

    /// Returns the terminal grid dimensions of `session_id`, or `CoreError::UnknownSession` when absent.
    pub fn session_terminal_size(&self, session_id: SessionId) -> Result<TerminalSize, CoreError> {
        if self.controller.session(session_id).is_none() {
            return Err(CoreError::UnknownSession(session_id));
        }
        match self.terminals.get(&session_id) {
            Some(terminal) => Ok(terminal.size()),
            None => Err(CoreError::UnknownSession(session_id)),
        }
    }

    /// Returns `(bracketed_paste_enabled, application_cursor_keys_enabled)` for `session_id` before any write (`PROG-064`).
    pub fn session_terminal_modes(&self, session_id: SessionId) -> Result<(bool, bool), CoreError> {
        if self.controller.session(session_id).is_none() {
            return Err(CoreError::UnknownSession(session_id));
        }
        match self.terminals.get(&session_id) {
            Some(terminal) => Ok((
                terminal.bracketed_paste_enabled()?,
                terminal.application_cursor_keys_enabled()?,
            )),
            None => Ok((false, false)),
        }
    }

    /// Takes the latest pending write-only OSC 52 clipboard payload emitted by the active Session.
    pub fn take_pending_clipboard_write(&mut self) -> Option<String> {
        self.pending_clipboard_write.take()
    }

    /// Returns discovered chat artifacts for `session_id` ordered newest-first.
    pub fn session_artifacts(&self, session_id: SessionId) -> &[DiscoveredArtifact] {
        self.discovered_artifacts
            .get(&session_id)
            .map_or(&[], SessionArtifacts::items)
    }

    /// Returns archived missing chat artifacts for `session_id` ordered newest-first.
    pub fn missing_session_artifacts(&self, session_id: SessionId) -> &[DiscoveredArtifact] {
        self.discovered_artifacts
            .get(&session_id)
            .map_or(&[], SessionArtifacts::missing_items)
    }

    /// Removes the discovered artifact matching `dedup_key` from `session_id`, returning it if present.
    pub fn remove_session_artifact(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
    ) -> Option<DiscoveredArtifact> {
        self.discovered_artifacts
            .get_mut(&session_id)?
            .remove_by_dedup_key(dedup_key)
    }

    /// Removes a missing artifact from `session_id`'s visible list and archives it in the bounded missing set for later auto-restore.
    pub fn prune_missing_session_artifact(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
    ) -> Option<DiscoveredArtifact> {
        let store = self.discovered_artifacts.get_mut(&session_id)?;
        let removed = store.remove_by_dedup_key(dedup_key)?;
        store.archive_missing(removed.clone());
        Some(removed)
    }

    /// Restores a previously removed artifact into its owning open Session in `last_seen_seq` order without duplicates.
    pub fn restore_session_artifact(&mut self, artifact: DiscoveredArtifact) -> bool {
        if self.controller.session(artifact.session_id).is_none() {
            return false;
        }
        self.discovered_artifacts
            .entry(artifact.session_id)
            .or_default()
            .restore_artifact(artifact)
    }

    /// Returns discovered chat artifacts for the currently active Session ordered newest-first.
    pub fn active_session_artifacts(&self) -> &[DiscoveredArtifact] {
        let Some(active_id) = self.controller.active_session_id() else {
            return &[];
        };
        self.session_artifacts(active_id)
    }

    /// Returns the number of discovered chat artifacts tracked for the currently active Session.
    pub fn active_session_artifact_count(&self) -> usize {
        self.active_session_artifacts().len()
    }

    /// Returns discovered chat artifacts across all open Sessions ordered newest-first by sequence number.
    pub fn all_discovered_artifacts(&self) -> Vec<DiscoveredArtifact> {
        let mut all: Vec<DiscoveredArtifact> = self
            .discovered_artifacts
            .values()
            .flat_map(|store| store.items().iter().cloned())
            .collect();
        all.sort_by_key(|item| std::cmp::Reverse(item.last_seen_seq));
        all
    }

    /// Returns the total count of discovered chat artifacts across all open Sessions.
    pub fn total_discovered_artifact_count(&self) -> usize {
        self.discovered_artifacts
            .values()
            .map(SessionArtifacts::len)
            .sum()
    }

    /// Returns the monotonic sequence number of the latest discovered or promoted chat artifact (`0` when none).
    pub const fn latest_discovered_artifact_seq(&self) -> u64 {
        self.next_artifact_seq
    }

    /// Clears all discovered chat artifacts for `session_id`, returning `true` when any item was removed.
    pub fn clear_session_artifacts(&mut self, session_id: SessionId) -> bool {
        self.discovered_artifacts
            .get_mut(&session_id)
            .is_some_and(SessionArtifacts::clear)
    }

    /// Clears all discovered chat artifacts for the currently active Session.
    pub fn clear_active_session_artifacts(&mut self) -> bool {
        let Some(active_id) = self.controller.active_session_id() else {
            return false;
        };
        self.clear_session_artifacts(active_id)
    }

    /// Clears all discovered chat artifacts across every open Session.
    pub fn clear_all_discovered_artifacts(&mut self) -> bool {
        let mut cleared_any = false;
        for store in self.discovered_artifacts.values_mut() {
            cleared_any |= store.clear();
        }
        cleared_any
    }

    /// Returns a mutable reference to the active Session's terminal backend, if any Session is focused.
    fn active_terminal_mut(&mut self) -> Option<&mut T> {
        let active_id = self.controller.active_session_id()?;
        self.terminals.get_mut(&active_id)
    }

    /// Returns `true` only when the app window is focused and `session_id` is the active Session.
    fn is_session_effectively_focused(&self, session_id: SessionId) -> bool {
        self.window_focused && self.controller.active_session_id() == Some(session_id)
    }

    /// Updates `session_id`'s status and unread-attention badge in `CockpitController`, returning `true` if either changed.
    ///
    /// Skips Sessions currently owned by an external app (`external_app.is_some()`) so PTY silence,
    /// OSC attention, and agent-detector heuristics never overwrite explicit `set-status` states.
    fn sync_session_status(
        &mut self,
        session_id: SessionId,
        new_status: SessionStatus,
    ) -> Result<bool, CoreError> {
        let Some(session) = self.controller.session(session_id) else {
            return Ok(false);
        };
        if session.is_external_app() {
            return Ok(false);
        }
        let effective_focus = self.is_session_effectively_focused(session_id);
        let expected_unread = new_status == SessionStatus::NeedsAttention && !effective_focus;
        let current = Some((session.status, session.unread_attention));
        if current == Some((new_status, expected_unread)) {
            return Ok(false);
        }
        ignore_unknown_session(self.controller.set_session_status_with_focus(
            session_id,
            new_status,
            effective_focus,
        ))?;
        Ok(true)
    }

    /// Reconciles focus state for `session_id` in its detector and sends DECSET 1004 focus-in/out sequences when enabled.
    fn reconcile_session_focus(&mut self, session_id: SessionId) -> Result<bool, CoreError> {
        let effective_focus = self.is_session_effectively_focused(session_id);
        let mut status_changed = false;

        let now_ms = self.last_timestamp_ms;
        if let Some(detector) = self.detectors.get_mut(&session_id) {
            let new_status = detector.on_focus_changed_at(effective_focus, now_ms);
            status_changed |= self.sync_session_status(session_id, new_status)?;
        }

        let is_exited = self
            .detectors
            .get(&session_id)
            .is_some_and(SessionStateDetector::is_exited);
        if is_exited {
            self.reported_focus.remove(&session_id);
            return Ok(status_changed);
        }

        let focus_bytes = match self.terminals.get(&session_id) {
            Some(terminal) => terminal.encode_focus_event(effective_focus)?,
            None => None,
        };

        if let Some(sequence) = focus_bytes {
            if self.reported_focus.get(&session_id).copied() != Some(effective_focus) {
                if let Some(detector) = self.detectors.get_mut(&session_id) {
                    detector.on_terminal_redraw(now_ms);
                }
                ignore_unknown_session(self.session_backend.write_input(session_id, &sequence))?;
                self.reported_focus.insert(session_id, effective_focus);
            }
        } else {
            self.reported_focus.remove(&session_id);
        }

        Ok(status_changed)
    }

    /// Reconciles focus state and DECSET 1004 reporting across all open Sessions, returning the first error without aborting siblings.
    fn reconcile_all_focus(&mut self) -> Result<bool, CoreError> {
        self.pending_clipboard_write = None;
        let session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect();

        let mut changed = false;
        let mut first_error: Option<CoreError> = None;
        for session_id in session_ids {
            match self.reconcile_session_focus(session_id) {
                Ok(updated) => changed |= updated,
                Err(err) if first_error.is_none() => first_error = Some(err),
                Err(_) => {}
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(changed),
        }
    }

    /// Runs `reconcile_all_focus`, queueing any error in `deferred_errors` so the next `pump_events_at` surfaces it.
    fn reconcile_all_focus_deferred(&mut self) {
        if let Err(err) = self.reconcile_all_focus() {
            self.deferred_errors.push(err);
        }
    }

    /// Polls throttled Layer 2 process liveness, 1 Hz working directories, throttled footer telemetry, and silence timers for all non-exited Sessions at `now_ms`.
    fn poll_liveness_and_timers(&mut self, now_ms: u64) -> Result<bool, CoreError> {
        self.poll_liveness_and_timers_inner(now_ms, false)
    }

    /// Reconciles Layer 2 liveness, working directories, footer telemetry, viewport activity, agent detection,
    /// and detector timers across all non-exited Sessions at `now_ms`, bypassing throttles and dirty flags when `force_all` is `true`.
    fn poll_liveness_and_timers_inner(
        &mut self,
        now_ms: u64,
        force_all: bool,
    ) -> Result<bool, CoreError> {
        if self.controller.sessions().is_empty() {
            return Ok(false);
        }

        let tracks_dirty = self.session_backend.tracks_metadata_dirty();
        let metadata_dirty = self.session_backend.take_metadata_dirty();
        let any_enter_grace_expired = self
            .agent_enter_grace_until_ms
            .values()
            .any(|&until| now_ms >= until);
        // Clamp elapsed interval at zero if callers pass a non-advancing timestamp.
        let should_poll_liveness = force_all
            || if tracks_dirty {
                metadata_dirty || any_enter_grace_expired
            } else {
                metadata_dirty
                    || self
                        .last_liveness_poll_ms
                        .is_none_or(|last| now_ms.saturating_sub(last) >= LIVENESS_POLL_INTERVAL_MS)
            };
        let should_poll_working_directory = force_all
            || if tracks_dirty {
                metadata_dirty
            } else {
                metadata_dirty
                    || self.last_working_directory_poll_ms.is_none_or(|last| {
                        now_ms.saturating_sub(last) >= WORKING_DIRECTORY_POLL_INTERVAL_MS
                    })
            };
        let telemetry_interval_elapsed = force_all
            || self
                .last_telemetry_poll_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= TELEMETRY_POLL_INTERVAL_MS);
        let should_poll_telemetry =
            force_all || (telemetry_interval_elapsed && self.has_actionable_telemetry_dirty());
        let should_poll_artifact_viewport = self.is_active_artifact_viewport_scan_due(now_ms);
        let any_silence_timer_due = force_all
            || self
                .detectors
                .values()
                .any(|detector| detector.is_tick_due(now_ms));

        if !should_poll_liveness
            && !should_poll_working_directory
            && !should_poll_telemetry
            && !should_poll_artifact_viewport
            && !any_silence_timer_due
        {
            return Ok(false);
        }

        if should_poll_liveness {
            self.last_liveness_poll_ms = Some(now_ms);
        }
        if should_poll_working_directory {
            self.last_working_directory_poll_ms = Some(now_ms);
        }

        let session_ids: Vec<SessionId> = self
            .controller
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect();

        let active_session_id = self.controller.active_session_id();
        let mut changed = false;
        let mut ran_telemetry_poll = false;
        let mut ran_artifact_scan = false;
        let mut first_error: Option<CoreError> = None;
        for session_id in session_ids {
            let is_exited = self
                .detectors
                .get(&session_id)
                .is_some_and(SessionStateDetector::is_exited);
            if is_exited {
                continue;
            }

            let metadata_snapshot = (should_poll_liveness || should_poll_working_directory)
                .then(|| self.session_backend.session_metadata_snapshot(session_id));

            if should_poll_working_directory
                && let Some(raw_dir) = metadata_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.working_directory.as_deref())
            {
                match self.apply_backend_working_directory(session_id, raw_dir, force_all) {
                    Ok(updated) => changed |= updated,
                    Err(err) if first_error.is_none() => first_error = Some(err),
                    Err(_) => {}
                }
            }

            let liveness = if should_poll_liveness {
                metadata_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.liveness)
            } else {
                None
            };
            let in_enter_grace = self
                .agent_enter_grace_until_ms
                .get(&session_id)
                .is_some_and(|&until| now_ms < until);
            let mut liveness_is_stale_pre_enter_false = false;
            if let Some(liveness) = liveness {
                let previous_foreground_active = self
                    .last_foreground_job_active
                    .insert(session_id, liveness.foreground_job_active);
                if liveness.foreground_job_active {
                    self.agent_enter_grace_until_ms.remove(&session_id);
                    if (force_all || previous_foreground_active == Some(false))
                        && self.idle_shell_sessions.remove(&session_id)
                    {
                        self.telemetry_dirty_sessions.insert(session_id);
                    }
                } else if previous_foreground_active == Some(false) && in_enter_grace {
                    liveness_is_stale_pre_enter_false = true;
                } else {
                    self.agent_enter_grace_until_ms.remove(&session_id);
                    self.idle_shell_sessions.insert(session_id);
                    match self.clear_session_telemetry(session_id, now_ms) {
                        Ok(updated) => changed |= updated,
                        Err(err) if first_error.is_none() => first_error = Some(err),
                        Err(_) => {}
                    }
                }
            } else if !in_enter_grace {
                self.agent_enter_grace_until_ms.remove(&session_id);
            }
            if should_poll_liveness {
                let pane_title = metadata_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.pane_title.as_deref());
                let had_previous_synced_pane_title =
                    self.last_synced_pane_titles.contains_key(&session_id);
                let synced_title_changed = match pane_title {
                    Some(title) => {
                        let is_new = self
                            .last_synced_pane_titles
                            .get(&session_id)
                            .map(String::as_str)
                            != Some(title);
                        if is_new {
                            self.last_synced_pane_titles
                                .insert(session_id, title.to_string());
                        }
                        is_new
                    }
                    None => {
                        self.last_synced_pane_titles.remove(&session_id);
                        false
                    }
                };
                let is_initial_idle_pane_title = !had_previous_synced_pane_title
                    && self.idle_shell_sessions.contains(&session_id);
                if synced_title_changed
                    && !is_initial_idle_pane_title
                    && let Some(title) = pane_title
                {
                    match self.sync_session_title_from_terminal(session_id, title, true) {
                        Ok(updated) => changed |= updated,
                        Err(err) if first_error.is_none() => first_error = Some(err),
                        Err(_) => {}
                    }
                }

                if liveness.is_some_and(|live| !live.foreground_job_active)
                    && !liveness_is_stale_pre_enter_false
                {
                    match self.reset_session_detected_agent(session_id) {
                        Ok(updated) => changed |= updated,
                        Err(err) if first_error.is_none() => first_error = Some(err),
                        Err(_) => {}
                    }
                } else if !self.idle_shell_sessions.contains(&session_id) {
                    let fg_command = metadata_snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.foreground_command.as_deref());
                    let agent_title_changed = match pane_title {
                        Some(title) => {
                            let is_new = self
                                .last_backend_pane_titles
                                .get(&session_id)
                                .map(String::as_str)
                                != Some(title);
                            if is_new {
                                self.last_backend_pane_titles
                                    .insert(session_id, title.to_string());
                            }
                            is_new
                        }
                        None => {
                            self.last_backend_pane_titles.remove(&session_id);
                            false
                        }
                    };
                    let detected_agent = {
                        let detector = self.agent_detectors.entry(session_id).or_default();
                        if liveness.is_some_and(|live| live.foreground_job_active) {
                            let _ = detector.on_foreground_liveness(true);
                        }
                        if !liveness_is_stale_pre_enter_false {
                            let _ = detector.on_foreground_command(fg_command);
                        }
                        if agent_title_changed && let Some(title) = pane_title {
                            let _ = detector.on_title(title);
                        }
                        detector.resolve()
                    };
                    match self.sync_session_detected_agent(session_id, detected_agent) {
                        Ok(updated) => changed |= updated,
                        Err(err) if first_error.is_none() => first_error = Some(err),
                        Err(_) => {}
                    }
                }
            }

            if (force_all
                || (telemetry_interval_elapsed
                    && self.telemetry_dirty_sessions.contains(&session_id)))
                && !self.idle_shell_sessions.contains(&session_id)
            {
                ran_telemetry_poll = true;
                match self.poll_session_footer_telemetry(session_id, now_ms, force_all) {
                    Ok(updated) => changed |= updated,
                    Err(err) if first_error.is_none() => first_error = Some(err),
                    Err(_) => {}
                }
            }

            if should_poll_artifact_viewport && active_session_id == Some(session_id) {
                ran_artifact_scan = true;
                match self.poll_session_artifact_viewport(session_id) {
                    Ok(updated) => changed |= updated,
                    Err(err) if first_error.is_none() => first_error = Some(err),
                    Err(_) => {}
                }
            }

            let next_status = {
                let Some(detector) = self.detectors.get_mut(&session_id) else {
                    continue;
                };
                if let Some(liveness) = liveness {
                    let _ = detector.on_process_liveness(liveness, now_ms);
                }
                detector.on_tick(now_ms)
            };

            match self.sync_session_status(session_id, next_status) {
                Ok(updated) => changed |= updated,
                Err(err) if first_error.is_none() => first_error = Some(err),
                Err(_) => {}
            }
        }

        if ran_telemetry_poll {
            self.last_telemetry_poll_ms = Some(now_ms);
        }
        if ran_artifact_scan {
            self.last_artifact_scan_ms = Some(now_ms);
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(changed),
        }
    }

    /// Queries `SessionBackend::session_working_directory` for `session_id` and syncs `CockpitController` when changed, missing, or `force` is `true`.
    fn poll_session_working_directory(
        &mut self,
        session_id: SessionId,
        force: bool,
    ) -> Result<bool, CoreError> {
        let Some(raw_dir) = self.session_backend.session_working_directory(session_id) else {
            return Ok(false);
        };
        self.apply_backend_working_directory(session_id, &raw_dir, force)
    }

    /// Normalizes a backend-reported working directory for `session_id` and syncs `CockpitController` when changed, missing, or `force` is `true` (`RULE-027`).
    fn apply_backend_working_directory(
        &mut self,
        session_id: SessionId,
        raw_dir: &str,
        force: bool,
    ) -> Result<bool, CoreError> {
        let Some(normalized) = decode_working_directory_path(raw_dir) else {
            return Ok(false);
        };

        let backend_changed = self
            .last_backend_working_directories
            .get(&session_id)
            .map(String::as_str)
            != Some(normalized.as_str());
        let controller_missing = self
            .controller
            .session(session_id)
            .is_some_and(|session| session.working_directory.is_none());

        if !force && !backend_changed && !controller_missing {
            return Ok(false);
        }

        self.last_backend_working_directories
            .insert(session_id, normalized.clone());
        self.sync_session_working_directory(session_id, normalized)
    }

    /// Writes `normalized` working directory into `CockpitController` if it differs from the stored path;
    /// auto-names unnamed generic/bare-hostname Sessions from the directory basename, returning `true` when updated.
    fn sync_session_working_directory(
        &mut self,
        session_id: SessionId,
        normalized: String,
    ) -> Result<bool, CoreError> {
        let already_matches = self
            .controller
            .session(session_id)
            .and_then(|session| session.working_directory.as_deref())
            == Some(normalized.as_str());
        if already_matches {
            return Ok(false);
        }
        ignore_unknown_session(
            self.controller
                .set_session_working_directory(session_id, normalized.clone()),
        )?;
        let Some(session) = self.controller.session(session_id) else {
            return Ok(false);
        };
        if !session.user_named
            && !session.is_external_app()
            && !session.is_webview()
            && !session.is_helper
        {
            let host = self
                .controller
                .hosts()
                .iter()
                .find(|candidate| candidate.id == session.host_id);
            if is_generic_placeholder_title(&session.title, host)
                && let Some(dir_name) = auto_session_title_from_working_directory(&normalized)
                && session.title != dir_name
            {
                ignore_unknown_session(
                    self.controller
                        .apply_auto_session_title(session_id, dir_name)
                        .map(|_| ()),
                )?;
            }
        }
        Ok(self.controller.session(session_id).is_some())
    }

    /// Normalizes a live terminal title and applies it to `CockpitController` only when it differs from both the previous normalized terminal title and the Session's current title.
    fn sync_session_title_from_terminal(
        &mut self,
        session_id: SessionId,
        raw_title: &str,
        filter_bare_hostname: bool,
    ) -> Result<bool, CoreError> {
        let Some(normalized) = normalize_terminal_session_title(raw_title) else {
            return Ok(false);
        };
        let Some(session) = self.controller.session(session_id) else {
            return Ok(false);
        };
        if session.is_external_app() {
            return Ok(false);
        }
        if filter_bare_hostname {
            let host = self
                .controller
                .hosts()
                .iter()
                .find(|candidate| candidate.id == session.host_id);
            if is_bare_hostname_pane_title(&normalized, host) {
                return Ok(false);
            }
        }
        if self
            .last_terminal_normalized_title
            .get(&session_id)
            .map(String::as_str)
            == Some(normalized.as_str())
        {
            return Ok(false);
        }
        let already_matches = session.title == normalized;
        self.last_terminal_normalized_title
            .insert(session_id, normalized.clone());
        if already_matches {
            return Ok(false);
        }
        match self
            .controller
            .apply_auto_session_title(session_id, normalized)
        {
            Ok(applied) => Ok(applied),
            Err(CoreError::UnknownSession(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Returns `true` when `session_id` currently has Layer 1 OSC 7501 or Layer 2 terminal footer context %.
    pub fn has_primary_context_telemetry(&self, session_id: SessionId) -> bool {
        self.osc_telemetry
            .get(&session_id)
            .and_then(|telemetry| telemetry.context_used_percent)
            .is_some()
            || self
                .footer_telemetry
                .get(&session_id)
                .and_then(|telemetry| telemetry.context_used_percent)
                .is_some()
    }

    /// Sets or clears the Layer 3 direct-transcript fallback context percentage for `session_id`.
    ///
    /// Layer 1 OSC 7501 and Layer 2 terminal footer telemetry always take precedence over this fallback,
    /// and idle shell Sessions ignore non-empty fallback updates so exiting an agent immediately clears `ctx%`.
    pub fn set_session_fallback_context_percent(
        &mut self,
        session_id: SessionId,
        context_used_percent: Option<u8>,
        now_ms: u64,
    ) -> Result<bool, CoreError> {
        if self.controller.session(session_id).is_none() {
            return Ok(false);
        }
        if self.idle_shell_sessions.contains(&session_id) {
            self.fallback_context_percent.remove(&session_id);
            return self.sync_session_telemetry(session_id, now_ms);
        }
        match context_used_percent {
            Some(percent) => {
                self.fallback_context_percent
                    .insert(session_id, percent.min(100));
            }
            None => {
                self.fallback_context_percent.remove(&session_id);
            }
        }
        self.sync_session_telemetry(session_id, now_ms)
    }

    /// Computes effective telemetry for `session_id` with Layer 1 OSC 7501 > Layer 2 footer > Layer 3 transcript fallback precedence.
    fn effective_telemetry(&self, session_id: SessionId) -> SessionTelemetry {
        let osc = self
            .osc_telemetry
            .get(&session_id)
            .cloned()
            .unwrap_or_default();
        let footer = self
            .footer_telemetry
            .get(&session_id)
            .cloned()
            .unwrap_or_default();
        let fallback = SessionTelemetry {
            context_used_percent: self.fallback_context_percent.get(&session_id).copied(),
            ..SessionTelemetry::default()
        };
        merge_session_telemetry(osc, merge_session_telemetry(footer, fallback))
    }

    /// Writes `session_id`'s effective telemetry into `CockpitController` and syncs active subagent state into `SessionStateDetector`.
    fn sync_session_telemetry(
        &mut self,
        session_id: SessionId,
        now_ms: u64,
    ) -> Result<bool, CoreError> {
        let effective = self.effective_telemetry(session_id);
        let active_subagents = effective.active_subagents.unwrap_or(0);
        let mut changed = false;
        let current_matches = self
            .controller
            .session(session_id)
            .map(|session| session.telemetry == effective);
        if current_matches != Some(true) {
            ignore_unknown_session(self.controller.set_session_telemetry(session_id, effective))?;
            changed |= current_matches.is_some();
        }
        if let Some(detector) = self.detectors.get_mut(&session_id) {
            let status = detector.on_active_subagents_changed(active_subagents, now_ms);
            changed |= self.sync_session_status(session_id, status)?;
        }
        Ok(changed)
    }

    /// Clears Layer 1 and Layer 2 telemetry for `session_id`, resets `CockpitController` telemetry, and syncs `active_subagents = 0` into `SessionStateDetector`.
    fn clear_session_telemetry(
        &mut self,
        session_id: SessionId,
        now_ms: u64,
    ) -> Result<bool, CoreError> {
        self.osc_telemetry.remove(&session_id);
        self.footer_telemetry.remove(&session_id);
        self.fallback_context_percent.remove(&session_id);
        self.telemetry_dirty_sessions.remove(&session_id);
        self.sync_session_telemetry(session_id, now_ms)
    }

    /// Merges an authoritative Layer 1 OSC 7501 telemetry update into `session_id` and syncs both `CockpitController` and `SessionStateDetector`.
    fn apply_osc_telemetry(
        &mut self,
        session_id: SessionId,
        update: SessionTelemetry,
        now_ms: u64,
    ) -> Result<bool, CoreError> {
        self.idle_shell_sessions.remove(&session_id);
        let existing = self.osc_telemetry.remove(&session_id).unwrap_or_default();
        let merged = merge_session_telemetry(update, existing);
        self.osc_telemetry.insert(session_id, merged);
        self.sync_session_telemetry(session_id, now_ms)
    }

    /// Applies an authoritative Layer 1 lifecycle state and/or structured telemetry update
    /// (for example from Claude Code lifecycle hooks and `statusLine` telemetry) to `session_id`.
    ///
    /// When `clear_context` is `true` (e.g., after `/clear` or `/resume`), stale context occupancy
    /// fields are cleared from Layer 1, Layer 2, and Layer 3 caches before merging `telemetry`.
    /// Returns `true` when Session status or telemetry changed.
    pub fn apply_layer1_agent_telemetry(
        &mut self,
        session_id: SessionId,
        program_state: Option<crate::terminal::ProgramStatusState>,
        telemetry: Option<SessionTelemetry>,
        clear_context: bool,
        now_ms: u64,
    ) -> Result<bool, CoreError> {
        if self.controller.session(session_id).is_none() {
            return Ok(false);
        }
        let mut changed = false;
        if clear_context {
            self.fallback_context_percent.remove(&session_id);
            if let Some(osc) = self.osc_telemetry.get_mut(&session_id) {
                osc.context_used_percent = None;
                osc.context_tokens = None;
                osc.context_window = None;
                osc.model_label = None;
                osc.effort_label = None;
            }
            if let Some(footer) = self.footer_telemetry.get_mut(&session_id) {
                footer.context_used_percent = None;
                footer.context_tokens = None;
                footer.context_window = None;
                footer.model_label = None;
                footer.effort_label = None;
            }
            changed |= self.sync_session_telemetry(session_id, now_ms)?;
        }
        if let Some(update) = telemetry {
            changed |= self.apply_osc_telemetry(session_id, update, now_ms)?;
        }
        if let Some(state) = program_state {
            self.idle_shell_sessions.remove(&session_id);
            if let Some(detector) = self.detectors.get_mut(&session_id) {
                let event = TerminalEvent::ProgramStatus(crate::terminal::ProgramStatusEvent {
                    state,
                    kind: None,
                    progress: None,
                    message: None,
                });
                let next_status = detector.on_terminal_event(&event, now_ms);
                changed |= self.sync_session_status(session_id, next_status)?;
            }
        }
        Ok(changed)
    }

    /// Writes `session_id`'s resolved `DetectedAgentKind` into `CockpitController` when changed; returns `true` when updated.
    fn sync_session_detected_agent(
        &mut self,
        session_id: SessionId,
        detected_agent: DetectedAgentKind,
    ) -> Result<bool, CoreError> {
        let current = self
            .controller
            .session(session_id)
            .map(|session| session.detected_agent);
        if current == Some(detected_agent) {
            return Ok(false);
        }
        ignore_unknown_session(
            self.controller
                .set_session_detected_agent(session_id, detected_agent),
        )?;
        Ok(current.is_some())
    }

    /// Resets `session_id`'s agent detector via Signal 0 and syncs `DetectedAgentKind::Shell` to `CockpitController`.
    fn reset_session_detected_agent(&mut self, session_id: SessionId) -> Result<bool, CoreError> {
        let detected = self
            .agent_detectors
            .entry(session_id)
            .or_default()
            .on_idle_shell_reset();
        self.sync_session_detected_agent(session_id, detected)
    }

    /// Replaces extra lowercased statusline footer keywords sourced from configured `[agents.*]` profiles,
    /// filtering out empty entries and keywords already covered by built-in `STATUSLINE_KEYWORDS` so default
    /// setups perform zero duplicate scans on the 500 ms hot path.
    pub fn set_extra_telemetry_keywords(&mut self, keywords: Vec<String>) {
        let mut filtered = Vec::new();
        for raw in keywords {
            let trimmed = raw.trim();
            if trimmed.is_empty() || is_builtin_statusline_keyword(trimmed) {
                continue;
            }
            let lowered = trimmed.to_ascii_lowercase();
            if !filtered.contains(&lowered) {
                filtered.push(lowered);
            }
        }
        self.extra_telemetry_keywords = filtered;
    }

    /// Scans the bottom visible rows of a non-idle Session for Layer 2 footer telemetry, 4-way viewport activity classification, and Signal 3 agent hints.
    ///
    /// When `force` is `true`, bypasses `telemetry_dirty_sessions` and `needs_footer_scan` so manual refreshes reconcile every live bottom-anchored viewport immediately.
    fn poll_session_footer_telemetry(
        &mut self,
        session_id: SessionId,
        now_ms: u64,
        force: bool,
    ) -> Result<bool, CoreError> {
        if (!force && !self.telemetry_dirty_sessions.contains(&session_id))
            || self.idle_shell_sessions.contains(&session_id)
        {
            return Ok(false);
        }
        if !force && !self.needs_footer_scan(session_id) {
            self.telemetry_dirty_sessions.remove(&session_id);
            return Ok(false);
        }
        let Some(terminal) = self.terminals.get_mut(&session_id) else {
            return Ok(false);
        };
        if !terminal.is_viewport_at_bottom()? {
            return Ok(false);
        }
        let snapshot = terminal.snapshot_shared()?;
        self.telemetry_dirty_sessions.remove(&session_id);
        let observation = ViewportObserver::observe(&snapshot, &self.extra_telemetry_keywords);
        if let Some(mut existing) = self.footer_telemetry.remove(&session_id) {
            // Always drop live `active_subagents` from the prior scan so idle prompts settle cleanly
            // when subagent rows disappear, while preserving last-good context/model metadata across
            // transient TUI overlays and partial footer redraws (Signal 0 / OSC 133;D clears via `clear_session_telemetry`).
            existing.active_subagents = None;
            let merged = merge_session_telemetry(observation.telemetry, existing);
            if !merged.is_empty() {
                self.footer_telemetry.insert(session_id, merged);
            }
        } else if !observation.telemetry.is_empty() {
            self.footer_telemetry.insert(session_id, observation.telemetry);
        }
        let telemetry_changed = self.sync_session_telemetry(session_id, now_ms)?;
        let active_work_changed = if let Some(detector) = self.detectors.get_mut(&session_id) {
            let status = detector.on_viewport_activity_changed(observation.activity, now_ms);
            self.sync_session_status(session_id, status)?
        } else {
            false
        };
        let detected_agent = self
            .agent_detectors
            .entry(session_id)
            .or_default()
            .on_footer_agent(observation.detected_agent);
        let agent_changed = self.sync_session_detected_agent(session_id, detected_agent)?;
        Ok(telemetry_changed || active_work_changed || agent_changed)
    }

    /// Scans soft-wrapped logical viewport lines of a dirty focused active Session for Layer 2 chat artifacts.
    fn poll_session_artifact_viewport(&mut self, session_id: SessionId) -> Result<bool, CoreError> {
        if !self.window_focused
            || self.controller.active_session_id() != Some(session_id)
            || !self.artifact_dirty_sessions.remove(&session_id)
        {
            return Ok(false);
        }
        let Some(terminal) = self.terminals.get_mut(&session_id) else {
            return Ok(false);
        };
        let snapshot = terminal.snapshot_shared()?;
        let mut candidates = Vec::new();
        scan_snapshot_wrapped_artifacts(&snapshot, &mut candidates);
        if candidates.is_empty() {
            return Ok(false);
        }
        Ok(self.record_discovered_candidates_with_wrap(session_id, candidates, false))
    }

    /// Flushes any trailing non-newline-terminated line buffered in `session_id`'s stream scanner before exit.
    fn flush_session_artifact_scanner(&mut self, session_id: SessionId) -> bool {
        let Some(scanner) = self.artifact_scanners.get_mut(&session_id) else {
            return false;
        };
        let mut trailing = Vec::new();
        scanner.flush_pending(&mut trailing);
        if trailing.is_empty() {
            return false;
        }
        self.record_discovered_candidates(session_id, trailing, true)
    }

    /// Records extracted artifact candidates into `session_id`'s bounded deduplicated ring buffer.
    fn record_discovered_candidates(
        &mut self,
        session_id: SessionId,
        candidates: Vec<RawArtifactCandidate>,
        promote_existing: bool,
    ) -> bool {
        self.record_discovered_candidates_with_wrap(
            session_id,
            candidates.into_iter().map(|candidate| (candidate, false)),
            promote_existing,
        )
    }

    /// Records extracted artifact candidates alongside Layer-2 wrapped-line flags into `session_id`'s bounded ring buffer.
    fn record_discovered_candidates_with_wrap(
        &mut self,
        session_id: SessionId,
        candidates: impl IntoIterator<Item = (RawArtifactCandidate, bool)>,
        promote_existing: bool,
    ) -> bool {
        let Some((session_host_id, working_directory)) = self
            .controller
            .session(session_id)
            .map(|session| (session.host_id.clone(), session.working_directory.clone()))
        else {
            return false;
        };
        let store = self.discovered_artifacts.entry(session_id).or_default();
        let context = DiscoveryContext {
            session_id,
            session_host_id: &session_host_id,
            local_host_id: &self.local_host_id,
            working_directory: working_directory.as_deref(),
        };
        let mut changed = false;
        for (candidate, reconstructed_wrapped_line) in candidates {
            changed |= store.record(
                candidate,
                context,
                &mut self.next_artifact_seq,
                promote_existing,
                reconstructed_wrapped_line,
            );
        }
        changed
    }

    /// Writes raw user bytes to `session_id`, snapping scrollback to the live prompt and clearing `NeedsAttention`.
    fn write_user_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        self.session_backend.write_input(session_id, bytes)?;
        let submitted_rename = {
            let line_buffer = self.input_line_buffers.entry(session_id).or_default();
            feed_input_line_buffer(line_buffer, bytes)
        };
        if let Some(new_title) = submitted_rename
            && self.controller.session(session_id).is_some_and(|session| {
                session
                    .detected_agent
                    .harness_profile()
                    .supports_rename_slash_command
            })
        {
            self.rename_session(session_id, new_title)?;
        }
        if bytes.contains(&b'\r') || bytes.contains(&b'\n') {
            self.idle_shell_sessions.remove(&session_id);
            self.agent_enter_grace_until_ms.insert(
                session_id,
                self.last_timestamp_ms
                    .saturating_add(AGENT_POST_ENTER_LIVENESS_GRACE_MS),
            );
            let _ = self
                .agent_detectors
                .entry(session_id)
                .or_default()
                .on_user_enter();
        }
        if let Some(terminal) = self.terminals.get_mut(&session_id) {
            terminal.scroll_viewport(TerminalScroll::Bottom)?;
        }
        if let Some(detector) = self.detectors.get_mut(&session_id) {
            let status = detector.on_user_input(bytes, self.last_timestamp_ms);
            let _ = self.sync_session_status(session_id, status)?;
        }
        Ok(())
    }

    /// Feeds PTY output bytes into `session_id`'s terminal engine and drains resulting OSC/BEL/reply events into controller and detector state.
    ///
    /// Returns `Ok((chrome_changed, vt_parse_us))`, where `vt_parse_us` is measured strictly when `debug_mode == true` (zero timer overhead when off).
    fn apply_session_output(
        &mut self,
        session_id: SessionId,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<(bool, u32), CoreError> {
        let debug_mode = self.controller.debug_mode();
        let Some(terminal) = self.terminals.get_mut(&session_id) else {
            // In-flight bytes for a Session that was already closed can safely be dropped.
            return Ok((false, 0));
        };
        let vt_start = debug_mode.then(Instant::now);
        terminal.feed_bytes(bytes)?;
        let vt_parse_us = vt_start.map_or(0, |start| {
            u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX)
        });
        let terminal_events = terminal.drain_events();
        let is_exited = self
            .detectors
            .get(&session_id)
            .is_some_and(SessionStateDetector::is_exited);
        if !bytes.is_empty() && !is_exited {
            self.artifact_dirty_sessions.insert(session_id);
            if !self.idle_shell_sessions.contains(&session_id) {
                self.telemetry_dirty_sessions.insert(session_id);
            }
        }
        let mut chrome_changed = false;
        let mut first_error: Option<CoreError> = None;

        if !bytes.is_empty() {
            let mut stream_candidates = Vec::new();
            self.artifact_scanners
                .entry(session_id)
                .or_default()
                .feed(bytes, &mut stream_candidates);
            if !stream_candidates.is_empty() {
                chrome_changed |=
                    self.record_discovered_candidates(session_id, stream_candidates, true);
            }
        }

        // Record Layer 3 byte activity before Layer 1 terminal events so completion markers win the chunk.
        let has_non_bell_output = bytes
            .iter()
            .any(|&byte| byte != ASCII_BEL && byte != ASCII_NUL);
        if has_non_bell_output && let Some(detector) = self.detectors.get_mut(&session_id) {
            let status = detector.on_output_bytes(bytes.len(), now_ms);
            match self.sync_session_status(session_id, status) {
                Ok(updated) => chrome_changed |= updated,
                Err(err) if first_error.is_none() => first_error = Some(err),
                Err(_) => {}
            }
        }

        for term_event in terminal_events {
            if let Some(detector) = self.detectors.get_mut(&session_id) {
                let status = detector.on_terminal_event(&term_event, now_ms);
                match self.sync_session_status(session_id, status) {
                    Ok(updated) => chrome_changed |= updated,
                    Err(err) if first_error.is_none() => first_error = Some(err),
                    Err(_) => {}
                }
            }

            let result = match term_event {
                TerminalEvent::PtyWrite(reply_bytes) => ignore_unknown_session(
                    self.session_backend
                        .write_terminal_reply(session_id, &reply_bytes),
                )
                .map(|()| false),
                TerminalEvent::WorkingDirectoryChanged(pwd) => {
                    if let Some(normalized) = decode_working_directory_path(&pwd) {
                        self.session_backend.notify_osc7_working_directory(
                            session_id,
                            &normalized,
                            now_ms,
                        );
                        self.sync_session_working_directory(session_id, normalized)
                    } else {
                        Ok(false)
                    }
                }
                TerminalEvent::ClipboardWrite(text) => {
                    // Only honor OSC 52 when policy allows it and this Session is active AND the
                    // window is focused so background tabs or unfocused windows never overwrite clipboard.
                    let clipboard_allowed = self.terminal_vt_config.as_ref().is_none_or(|cfg| {
                        cfg.clipboard_write_policy == TerminalClipboardWritePolicy::Allow
                    });
                    if clipboard_allowed
                        && self.is_session_effectively_focused(session_id)
                        && !text.is_empty()
                        && text.len() <= MAX_OSC52_CLIPBOARD_BYTES
                    {
                        self.pending_clipboard_write = Some(text);
                    }
                    Ok(false)
                }
                TerminalEvent::SessionTelemetry(telemetry) => {
                    self.apply_osc_telemetry(session_id, telemetry, now_ms)
                }
                TerminalEvent::ProgramStatus(ProgramStatusEvent {
                    state: ProgramStatusState::Clear,
                    ..
                }) => self.clear_session_telemetry(session_id, now_ms),
                TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandFinished {
                    ..
                }) => {
                    self.shell_integration_sessions.insert(session_id);
                    self.idle_shell_sessions.insert(session_id);
                    self.agent_enter_grace_until_ms.remove(&session_id);
                    let telemetry_changed = self.clear_session_telemetry(session_id, now_ms)?;
                    let agent_changed = self.reset_session_detected_agent(session_id)?;
                    Ok(telemetry_changed || agent_changed)
                }
                TerminalEvent::ShellIntegration(ShellIntegrationEvent::CommandExecuted) => {
                    self.shell_integration_sessions.insert(session_id);
                    let telemetry_changed = self.clear_session_telemetry(session_id, now_ms)?;
                    let detected_agent = self
                        .agent_detectors
                        .entry(session_id)
                        .or_default()
                        .on_command_started();
                    let agent_changed =
                        self.sync_session_detected_agent(session_id, detected_agent)?;
                    self.idle_shell_sessions.remove(&session_id);
                    if !is_exited {
                        self.telemetry_dirty_sessions.insert(session_id);
                    }
                    Ok(telemetry_changed || agent_changed)
                }
                TerminalEvent::ShellIntegration(_) => {
                    self.shell_integration_sessions.insert(session_id);
                    Ok(false)
                }
                TerminalEvent::HyperlinkDiscovered(uri) => {
                    if let Some(candidate) = parse_osc8_artifact_candidate(&uri) {
                        Ok(self.record_discovered_candidates(session_id, vec![candidate], true))
                    } else {
                        Ok(false)
                    }
                }
                TerminalEvent::TitleChanged(title) => {
                    let detected_agent = self
                        .agent_detectors
                        .entry(session_id)
                        .or_default()
                        .on_title(&title);
                    let agent_changed =
                        self.sync_session_detected_agent(session_id, detected_agent)?;
                    let title_changed =
                        self.sync_session_title_from_terminal(session_id, &title, true)?;
                    Ok(agent_changed || title_changed)
                }
                TerminalEvent::Bell
                | TerminalEvent::DesktopNotification { .. }
                | TerminalEvent::ProgressReport { .. }
                | TerminalEvent::ProgramStatus(_) => Ok(false),
            };
            match result {
                Ok(updated) => chrome_changed |= updated,
                Err(err) if first_error.is_none() => first_error = Some(err),
                Err(_) => {}
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok((chrome_changed, vt_parse_us)),
        }
    }
}

/// Queries live terminal safety-gate flags into a `ClickCursorContext` (`RULE-027`).
fn build_click_cursor_context<T: TerminalBackend>(
    terminal: &T,
) -> Result<ClickCursorContext, CoreError> {
    Ok(ClickCursorContext {
        mouse_tracking_enabled: terminal.mouse_tracking_enabled()?,
        active_screen_is_alternate: terminal.active_screen_is_alternate()?,
        viewport_is_active: terminal.viewport_is_active()?,
        application_cursor_keys: terminal.application_cursor_keys_enabled()?,
        cursor_pending_wrap: terminal.cursor_pending_wrap()?,
    })
}

/// Inserts `session_id` into `modified` at most once per pump tick without hashing overhead.
fn record_modified_session(modified: &mut Vec<SessionId>, session_id: SessionId) {
    if !modified.contains(&session_id) {
        modified.push(session_id);
    }
}

/// Ignores `CoreError::UnknownSession` for late in-flight events belonging to an already-closed Session.
fn ignore_unknown_session(result: Result<(), CoreError>) -> Result<(), CoreError> {
    match result {
        Ok(()) | Err(CoreError::UnknownSession(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Normalizes a live terminal title (`OSC 0/2` or `tmux #{pane_title}`) for display as a Session title.
///
/// Maps line breaks and tabs to spaces, strips other control characters, trims surrounding
/// whitespace, strips leading transient braille spinner frames (`⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`) and Claude Code's
/// `✳` idle prefix plus following whitespace, truncates safely on a Unicode scalar boundary to
/// `MAX_SESSION_TITLE_CHARS`, and returns `None` when nothing non-blank remains.
pub fn normalize_terminal_session_title(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                cleaned.push(' ');
            }
            '\n' | '\t' => cleaned.push(' '),
            c if c.is_control() => {}
            c => cleaned.push(c),
        }
    }
    let stripped = cleaned.trim().trim_start_matches(|ch: char| {
        TRANSIENT_TITLE_BRAILLE_SPINNERS.contains(&ch) || ch.is_whitespace()
    });
    if stripped.is_empty() {
        return None;
    }
    let truncated: String = stripped.chars().take(MAX_SESSION_TITLE_CHARS).collect();
    let normalized = truncated.trim_end();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

/// Returns `true` when `raw` looks like a bare default hostname for `host` rather than a live session title.
pub fn is_bare_hostname_title(raw: &str, host: Option<&Host>) -> bool {
    is_bare_hostname_pane_title(raw.trim(), host)
}

/// Returns `true` when `title` is a generic shell/default label, generated `host #N` / `host session` placeholder,
/// `tmux %N` fallback, remote `<session>:<shell>` default, or bare hostname.
pub fn is_generic_placeholder_title(title: &str, host: Option<&Host>) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() || is_bare_hostname_pane_title(trimmed, host) {
        return true;
    }
    if is_generic_shell_title(trimmed) {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("tmux %")
        && !rest.is_empty()
        && rest.bytes().all(|byte| byte.is_ascii_digit())
    {
        return true;
    }
    if let Some(prefix) = trimmed.strip_suffix(" session")
        && matches_generic_placeholder_prefix(prefix, host)
    {
        return true;
    }
    if let Some((prefix, num)) = trimmed.rsplit_once(" #")
        && !num.is_empty()
        && num.bytes().all(|byte| byte.is_ascii_digit())
        && matches_generic_placeholder_prefix(prefix, host)
    {
        return true;
    }
    if let Some((session_part, window_part)) = trimmed.rsplit_once(':')
        && !session_part.is_empty()
        && !session_part.chars().any(char::is_whitespace)
        && is_generic_shell_title(window_part.trim())
    {
        return true;
    }
    false
}

/// Returns `true` when a tmux `window_name` is an intentional custom name rather than empty, generic,
/// generated `host #N` placeholder, or bare hostname.
pub fn is_custom_tmux_window_name(window_name: &str, host: Option<&Host>) -> bool {
    let trimmed = window_name.trim();
    !trimmed.is_empty() && !is_generic_placeholder_title(trimmed, host)
}

/// Extracts a safe auto-generated Session title from `raw_dir`'s basename, skipping `/` and `$HOME`
/// directories (including `/Users/<name>`, `/home/<name>`, `/root`, and `~`).
pub fn auto_session_title_from_working_directory(raw_dir: &str) -> Option<String> {
    let home = std::env::var("HOME").ok();
    auto_session_title_from_working_directory_with_home(raw_dir, home.as_deref())
}

/// Pure variant of `auto_session_title_from_working_directory` accepting an explicit `home_dir` for deterministic testing.
pub fn auto_session_title_from_working_directory_with_home(
    raw_dir: &str,
    home_dir: Option<&str>,
) -> Option<String> {
    let normalized = decode_working_directory_path(raw_dir)?;
    if is_root_or_home_directory(&normalized, home_dir) {
        return None;
    }
    let basename = normalized.rsplit('/').next().unwrap_or(&normalized).trim();
    if basename.is_empty() || basename == "." || basename == ".." {
        return None;
    }
    normalize_terminal_session_title(basename)
}

/// Resolves `(session_title, user_named)` for `CreateSession`, pinning explicit non-blank titles
/// and otherwise falling back to `working_directory` basename or `default_title`.
pub fn resolve_created_session_title(
    explicit_title: Option<&str>,
    working_directory: Option<&str>,
    default_title: String,
) -> (String, bool) {
    if let Some(trimmed) = explicit_title.map(str::trim).filter(|t| !t.is_empty()) {
        return (trimmed.to_string(), true);
    }
    if let Some(dir_title) = working_directory.and_then(auto_session_title_from_working_directory) {
        return (dir_title, false);
    }
    (default_title, false)
}

fn is_generic_shell_title(candidate: &str) -> bool {
    GENERIC_SHELL_TITLES
        .iter()
        .any(|shell| candidate.eq_ignore_ascii_case(shell))
}

fn matches_generic_placeholder_prefix(prefix: &str, host: Option<&Host>) -> bool {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_generic_shell_title(trimmed)
        || trimmed.eq_ignore_ascii_case("local")
        || is_bare_hostname_pane_title(trimmed, host)
    {
        return true;
    }
    host.is_some_and(|candidate| {
        trimmed.eq_ignore_ascii_case(candidate.id.as_str())
            || trimmed.eq_ignore_ascii_case(&candidate.label)
    })
}

fn is_root_or_home_directory(normalized: &str, home_dir: Option<&str>) -> bool {
    if normalized == "/" || normalized == "~" || normalized == "/root" {
        return true;
    }
    if let Some(home) = home_dir.and_then(decode_working_directory_path)
        && normalized == home
    {
        return true;
    }
    if let Some(rest) = normalized.strip_prefix('/') {
        let mut segments = rest.split('/');
        if let (Some(parent), Some(user), None) =
            (segments.next(), segments.next(), segments.next())
            && matches!(parent, "Users" | "home")
            && !user.is_empty()
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `normalized` looks like a bare default `tmux` hostname for `host` rather than a live session title.
fn is_bare_hostname_pane_title(normalized: &str, host: Option<&Host>) -> bool {
    if !is_valid_bare_hostname_syntax(normalized) {
        return false;
    }
    if normalized.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let lower = normalized.to_ascii_lowercase();
    if BARE_HOSTNAME_SUFFIXES
        .iter()
        .any(|suffix| lower.len() > suffix.len() && lower.ends_with(suffix))
    {
        return true;
    }
    let Some(host) = host else {
        return false;
    };
    let first_label = lower.split('.').next().unwrap_or(&lower);
    let matches_host_token = |token: &str| {
        let host_part = token.rsplit_once('@').map_or(token, |(_, host)| host);
        if host_part.is_empty() {
            return false;
        }
        if lower.eq_ignore_ascii_case(host_part) || first_label.eq_ignore_ascii_case(host_part) {
            return true;
        }
        let is_ipv4_literal = host_part
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
        if is_ipv4_literal {
            return false;
        }
        host_part
            .split('.')
            .next()
            .filter(|label| !label.is_empty())
            .is_some_and(|token_label| {
                lower.eq_ignore_ascii_case(token_label)
                    || first_label.eq_ignore_ascii_case(token_label)
            })
    };
    match &host.kind {
        crate::domain::HostKind::RemoteSsh { alias } => {
            matches_host_token(alias) || matches_host_token(host.id.as_str())
        }
        crate::domain::HostKind::Local => {
            !host.id.as_str().eq_ignore_ascii_case("local") && matches_host_token(host.id.as_str())
        }
    }
}

/// Returns `true` when `candidate` consists solely of ASCII hostname labels (`a-z`, `A-Z`, `0-9`, `-`, `.`) with no empty labels or leading/trailing hyphens.
fn is_valid_bare_hostname_syntax(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// Parses a terminal `/rename <new name>` slash command into a sanitized, bounded Session title.
///
/// Matches case-insensitive `/rename` followed by whitespace and a non-empty title, strips
/// control characters and matching outer quotes, trims whitespace, and clamps to
/// `MAX_SESSION_TITLE_CHARS`. Returns `None` for non-`/rename` lines or blank titles.
pub fn parse_rename_slash_command(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("/rename"))
        .and_then(|_| trimmed.get(7..))?;
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let cleaned: String = rest
        .chars()
        .filter_map(|ch| match ch {
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let trimmed_arg = cleaned.trim();
    let unquoted = trimmed_arg
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed_arg
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed_arg)
        .trim();
    let clamped: String = unquoted.chars().take(MAX_SESSION_TITLE_CHARS).collect();
    let final_title = clamped.trim();
    if final_title.is_empty() {
        None
    } else {
        Some(final_title.to_string())
    }
}

/// Feeds raw PTY input bytes into a per-Session line buffer, returning the last parsed `/rename`
/// title when Enter (`\r` or `\n`) is submitted.
fn feed_input_line_buffer(buffer: &mut String, bytes: &[u8]) -> Option<String> {
    let mut last_rename = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                // Skip ESC / CSI sequences (arrow keys, bracketed-paste markers, etc.).
                i += 1;
                if i < bytes.len() && bytes[i] == b'[' {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                } else if i < bytes.len() {
                    i += 1;
                }
            }
            b'\r' | b'\n' => {
                let submitted = std::mem::take(buffer);
                if let Some(title) = parse_rename_slash_command(&submitted) {
                    last_rename = Some(title);
                }
                i += 1;
            }
            0x7f | 0x08 => {
                buffer.pop();
                i += 1;
            }
            0x03 | 0x04 | 0x15 => {
                buffer.clear();
                i += 1;
            }
            b if b < 0x20 && b != b'\t' => {
                i += 1;
            }
            _ => match std::str::from_utf8(&bytes[i..]) {
                Ok(valid) => {
                    if let Some(ch) = valid.chars().next() {
                        let ch_len = ch.len_utf8();
                        if buffer.len().saturating_add(ch_len) <= MAX_INPUT_LINE_BUFFER_BYTES {
                            buffer.push(ch);
                        }
                        i += ch_len;
                    } else {
                        break;
                    }
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0
                        && let Ok(valid) = std::str::from_utf8(&bytes[i..i + valid_up_to])
                        && let Some(ch) = valid.chars().next()
                    {
                        let ch_len = ch.len_utf8();
                        if buffer.len().saturating_add(ch_len) <= MAX_INPUT_LINE_BUFFER_BYTES {
                            buffer.push(ch);
                        }
                        i += ch_len;
                        continue;
                    }
                    i += err.error_len().unwrap_or(1);
                }
            },
        }
    }
    last_rename
}
